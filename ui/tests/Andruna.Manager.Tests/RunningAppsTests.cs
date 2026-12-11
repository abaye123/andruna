using Andruna.Manager.Core.Settings;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Tests;

/// <summary>
/// Apps that run without a window (ADR 0187): the library says which, and
/// the app's page ends one.
/// </summary>
public sealed class RunningAppsTests
{
    private const string Package = "com.example.app";
    private static readonly KeyStrings Strings = new();

    private static FakeSysd Sysd(RunState? state, List<string> stopped, bool refuses = false) =>
        TestServices.PackageSysd([TestServices.Info(Package), TestServices.Info("com.example.other")], (id, req) =>
        {
            switch (req.Kind)
            {
                case SysdWire.Kind.StopApp:
                    stopped.Add(req.Package!);
                    if (refuses)
                    {
                        return TestWire.Encode(new SysdResponse.Error(SysdErrorCode.Busy, "did not stop"), id);
                    }

                    state = null;
                    goto case SysdWire.Kind.ListRunningApps;
                case SysdWire.Kind.ListRunningApps:
                    return TestWire.Encode(new SysdResponse.RunningApps(state is { } s ? [new(Package, s)] : []), id);
                default:
                    return null;
            }
        });

    private static AppPageViewModel Page(FakeSysd sysd) =>
        new(Package, new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings, TestServices.AppPage());

    [Fact]
    public async Task TheAppPage_StopsAnAppThatRunsInTheBackground()
    {
        var stopped = new List<string>();
        await using var sysd = Sysd(RunState.Background, stopped);
        var vm = Page(sysd);
        await vm.LoadAsync();
        Assert.True(vm.RunsInBackground && vm.CanStop);

        await vm.StopAsync();
        Assert.Equal([Package], stopped);
        Assert.False(vm.RunsInBackground);
        Assert.True(vm.CanStop);
        Assert.Null(vm.Notice);
    }

    [Theory]
    [InlineData(RunState.Window)]
    [InlineData(RunState.Cached)]
    [InlineData(null)]
    public async Task TheAppPage_ShowsNothingForTheOthers(RunState? state)
    {
        await using var sysd = Sysd(state, []);
        var vm = Page(sysd);
        await vm.LoadAsync();
        Assert.False(vm.RunsInBackground);
    }

    [Fact]
    public async Task TheAppPage_SaysWhyAStopFailed_AndAnOlderSysdTellsNothing()
    {
        await using var sysd = Sysd(RunState.Background, [], refuses: true);
        var vm = Page(sysd);
        await vm.LoadAsync();
        await vm.StopAsync();
        Assert.Equal("AppStopFailedTitle", vm.Notice?.Title);
        Assert.True(vm.RunsInBackground && vm.CanStop);

        await using var old = TestServices.PackageSysd([TestServices.Info(Package)]);
        var vm2 = Page(old);
        await vm2.LoadAsync();
        Assert.False(vm2.RunsInBackground);
        Assert.True(vm2.IsInstalled);
    }

    [Theory]
    [InlineData(RunState.Background, "LibraryRunsInBackground")]
    [InlineData(RunState.Cached, "")]
    public async Task TheLibrary_SaysWhichAppsRunInTheBackground(RunState state, string text)
    {
        await using var sysd = Sysd(state, []);
        var vm = TestServices.Library(new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings);
        await vm.RefreshAsync();
        Assert.Equal(text, vm.Packages.Single(p => p.PackageName == Package).StateText);
        Assert.Empty(vm.Packages.Single(p => p.PackageName != Package).StateText);
    }

    [Fact]
    public void ATile_SaysThatItsAppRunsInTheBackground()
    {
        var tile = new PackageTile(Package, "Example", "1.0", "", "5 MB");
        Assert.Equal("5 MB", tile.SizeOrStateText);
        var runs = new PackageTile(Package, "Example", "1.0", "", "5 MB") { StateText = "Runs" };
        Assert.Equal("Runs", runs.SizeOrStateText);
        Assert.EndsWith("Runs", runs.DetailText, StringComparison.Ordinal);
    }
}
