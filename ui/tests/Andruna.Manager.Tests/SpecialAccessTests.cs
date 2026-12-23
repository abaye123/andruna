using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Tests;

/// <summary>Settings > Special access: every app that asks for one, below it, with a switch.</summary>
public sealed class SpecialAccessTests
{
    private const string Overlay = "android.permission.SYSTEM_ALERT_WINDOW";
    private const string Install = "android.permission.REQUEST_INSTALL_PACKAGES";
    private static readonly KeyStrings Strings = new();

    /// <summary>A sysd with these settings per package; a package without any answers an error.</summary>
    private static FakeSysd Sysd(Dictionary<string, Dictionary<string, PermissionState>?> apps, List<(string, string, bool)> asked, bool refuses = false) =>
        TestServices.PackageSysd(apps.Keys.Select(p => TestServices.Info(p, p.Split('.')[^1])).ToList(), (id, req) =>
        {
            if (req.Kind is not (SysdWire.Kind.GetPermissions or SysdWire.Kind.SetPermission))
            {
                return null;
            }

            if (req.Kind == SysdWire.Kind.SetPermission)
            {
                asked.Add((req.Package!, req.Permission!, req.Allowed));
                if (refuses)
                {
                    return TestWire.Encode(new SysdResponse.Error(SysdErrorCode.NotPermitted, "no"), id);
                }

                apps[req.Package!]![req.Permission!] = req.Allowed ? PermissionState.On : PermissionState.Off;
            }

            return apps[req.Package!] is { } s
                ? TestWire.Encode(new SysdResponse.Permissions([.. s.Select(x => new PermissionSetting(x.Key, x.Value))]), id)
                : TestWire.Encode(new SysdResponse.Error(SysdErrorCode.Internal, "broken"), id);
        });

    private static async Task<SpecialAccessViewModel> Load(FakeSysd sysd)
    {
        var vm = new SpecialAccessViewModel(new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings, "en-US");
        await vm.LoadAsync();
        return vm;
    }

    private static string[] Shown(SpecialAccessViewModel vm) =>
        [.. vm.Groups.SelectMany(g => g.Apps.Select(a => $"{g.Title} {a.Label} {a.IsOn}"))];

    [Fact]
    public async Task EveryAppIsBelowTheAccessesItAsksFor()
    {
        await using var sysd = Sysd(
            new()
            {
                ["org.example.zebra"] = new() { [Overlay] = PermissionState.On, ["android.permission-group.CAMERA"] = PermissionState.On },
                ["org.example.alpha"] = new() { [Overlay] = PermissionState.Off, [Install] = PermissionState.On },
                // Neither a permission another app declares nor an access of a newer sysd.
                ["org.example.none"] = new() { ["org.example.READ"] = PermissionState.On, ["android.permission.NEWER"] = PermissionState.On },
            },
            []);
        var vm = await Load(sysd);
        Assert.Equal(
            ["Perm_REQUEST_INSTALL_PACKAGES alpha True", "Perm_SYSTEM_ALERT_WINDOW alpha False", "Perm_SYSTEM_ALERT_WINDOW zebra True"],
            Shown(vm));
        Assert.False(vm.IsEmpty);
        Assert.Null(vm.Notice);
    }

    [Fact]
    public async Task ASwitchChangesOneAppOnly()
    {
        var asked = new List<(string, string, bool)>();
        await using var sysd = Sysd(
            new()
            {
                ["org.example.a"] = new() { [Overlay] = PermissionState.Off },
                ["org.example.b"] = new() { [Overlay] = PermissionState.Off },
            },
            asked);
        var vm = await Load(sysd);
        var apps = Assert.Single(vm.Groups).Apps;
        await vm.SetAsync(apps[1], true);
        await vm.SetAsync(apps[1], true);
        Assert.Equal([("org.example.b", Overlay, true)], asked);
        Assert.Equal([false, true], apps.Select(a => a.IsOn));
        await vm.SetAsync(apps[1], false);
        Assert.Equal([false, false], apps.Select(a => a.IsOn));
    }

    [Fact]
    public async Task ARefusedChange_IsToldAndTheSwitchGoesBack()
    {
        await using var sysd = Sysd(new() { ["org.example.a"] = new() { [Overlay] = PermissionState.On } }, [], refuses: true);
        var vm = await Load(sysd);
        var app = Assert.Single(Assert.Single(vm.Groups).Apps);
        var raised = 0;
        app.PropertyChanged += (_, _) => raised++;
        await vm.SetAsync(app, false);
        Assert.True(app.IsOn);
        Assert.Equal(1, raised);
        Assert.Equal("AppInstallerFailedTitle", vm.Notice?.Title);
    }

    [Fact]
    public async Task WhatCannotBeRead_IsSaid_NotShownAsNothing()
    {
        await using var sysd = Sysd(new() { ["org.example.broken"] = null }, []);
        var vm = await Load(sysd);
        Assert.False(vm.IsEmpty);
        Assert.Equal("SpecialAccessUnreadTitle", vm.Notice?.Title);
        Assert.Contains("broken", vm.Notice?.Message);

        await using var none = Sysd([], []);
        var empty = await Load(none);
        Assert.True(empty.IsEmpty);
    }
}
