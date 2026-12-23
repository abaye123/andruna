using Andruna.Manager.Core.Platform;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Tests;

/// <summary>
/// Links in the browser that open an app (ADR 0199): the user is asked once,
/// in the install confirmation, and changes it on the app's page. sysd keeps
/// the choice and registers the schemes.
/// </summary>
public sealed class LinkSettingTests
{
    private const string Package = "com.example.app";
    private static readonly KeyStrings Strings = new();

    /// <summary>A sysd with one package (or file), its schemes and the choice as the real one keeps it.</summary>
    private static FakeSysd Sysd(List<LinkChoice> asked, LinkChoice choice = LinkChoice.Undecided, ulong installed = 0,
        string[]? schemes = null, bool refuses = false) =>
        TestServices.PackageSysd([TestServices.Info(Package)], (id, req) =>
        {
            SysdResponse State() => new SysdResponse.AppLinks(new AppLinksInfo(choice, [
                new(Package, choice == LinkChoice.On ? LinkState.Registered : LinkState.Off), new("taken", LinkState.Taken)]));
            switch (req.Kind)
            {
                case SysdWire.Kind.InspectPackage:
                    return TestWire.Encode(new SysdResponse.Details(new PackageDetails(
                        Package, 7, "1.2", "Example", 21, 34, "ab", 2, [], [], string.Empty, installed, string.Empty, schemes ?? [Package, "taken"])), id);
                case SysdWire.Kind.BeginInstall:
                    return TestWire.Encode(new SysdResponse.InstallBegun(1), id);
                case SysdWire.Kind.WaitInstall:
                    return TestWire.Encode(new SysdResponse.Installed(new InstallOutcome(Package, 7, "1.2", installed != 0, CompileStatus.Compiled, string.Empty, 1)), id);
                case SysdWire.Kind.GetAppLinks:
                    return TestWire.Encode(State(), id);
                case SysdWire.Kind.SetAppLinks:
                    asked.Add(req.LinkChoice);
                    if (refuses)
                    {
                        return TestWire.Encode(new SysdResponse.Error(SysdErrorCode.NotInstalled, "gone"), id);
                    }

                    choice = req.LinkChoice;
                    return TestWire.Encode(State(), id);
                default:
                    return null;
            }
        });

    private static InstallViewModel Install(FakeSysd sysd) =>
        new(@"C:\x\app.apk", new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings, "en-US");

    [Theory]
    [InlineData(true, LinkChoice.On)]
    [InlineData(false, LinkChoice.Off)]
    public async Task TheInstall_AsksAndKeepsTheAnswer(bool opens, LinkChoice kept)
    {
        var asked = new List<LinkChoice>();
        await using var sysd = Sysd(asked);
        var vm = Install(sysd);
        await vm.InspectAsync();
        Assert.True(vm.AsksLinks);
        Assert.Equal("\u2066com.example.app\u2069, \u2066taken\u2069", vm.LinksText);
        Assert.Empty(asked);

        vm.OpensLinks = opens;
        await vm.InstallAsync();

        Assert.Equal(InstallStage.Done, vm.Stage);
        Assert.Equal([kept], asked);
        Assert.DoesNotContain("InstallLinksFailed", vm.StatusText, StringComparison.Ordinal);
    }

    [Theory]
    [InlineData(LinkChoice.Undecided, true)]
    [InlineData(LinkChoice.On, false)]
    [InlineData(LinkChoice.Off, false)]
    public async Task AnUpdate_AsksOnlyWithoutAnEarlierChoice(LinkChoice before, bool asks)
    {
        var asked = new List<LinkChoice>();
        await using var sysd = Sysd(asked, before, installed: 6);
        var vm = Install(sysd);
        await vm.InspectAsync();
        Assert.Equal(asks, vm.AsksLinks);
        await vm.InstallAsync();
        Assert.Equal(asks ? 1 : 0, asked.Count);
    }

    [Fact]
    public async Task AnAppWithoutLinks_IsNotAskedAbout()
    {
        var asked = new List<LinkChoice>();
        await using var sysd = Sysd(asked, schemes: []);
        var vm = Install(sysd);
        await vm.InspectAsync();
        Assert.False(vm.AsksLinks);
        await vm.InstallAsync();
        Assert.Empty(asked);
    }

    [Fact]
    public async Task AFailedChoice_IsToldWithTheResult()
    {
        var asked = new List<LinkChoice>();
        await using var sysd = Sysd(asked, refuses: true);
        var vm = Install(sysd);
        await vm.InspectAsync();
        await vm.InstallAsync();
        Assert.Equal(InstallStage.Done, vm.Stage);
        Assert.Contains("InstallLinksFailed", vm.StatusText, StringComparison.Ordinal);
    }

    [Fact]
    public async Task TheAppPage_ShowsAndChangesIt()
    {
        var asked = new List<LinkChoice>();
        await using var sysd = Sysd(asked);
        var vm = new AppPageViewModel(Package, new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings, TestServices.AppPage());
        await vm.LoadAsync();
        Assert.True(vm.ShowsLinks && vm.CanChangeLinks);
        Assert.False(vm.OpensLinks);
        Assert.Equal("AppLinksTaken:\u2066taken\u2069", vm.LinksTakenText);

        await vm.SetOpensLinksAsync(true);
        Assert.True(vm.OpensLinks);
        await vm.SetOpensLinksAsync(true);
        await vm.SetOpensLinksAsync(false);
        Assert.False(vm.OpensLinks);
        Assert.Equal([LinkChoice.On, LinkChoice.Off], asked);
    }

    [Fact]
    public async Task TheAppPage_SaysWhyAChangeFailed_AndHidesTheCardForAnOlderSysd()
    {
        await using var sysd = Sysd([], refuses: true);
        var vm = new AppPageViewModel(Package, new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings, TestServices.AppPage());
        await vm.LoadAsync();
        await vm.SetOpensLinksAsync(true);
        Assert.False(vm.OpensLinks);
        Assert.Equal("AppInstallerFailedTitle", vm.Notice?.Title);

        await using var old = TestServices.PackageSysd([TestServices.Info(Package)]);
        var vm2 = new AppPageViewModel(Package, new ServiceConnection(old.Client(), new FakeHost(true)), Strings, TestServices.AppPage());
        await vm2.LoadAsync();
        Assert.False(vm2.ShowsLinks);
        Assert.Empty(vm2.LinksTakenText);
    }

    [Fact]
    public async Task TheAppPage_ShowsWhatTheSitesSaid_ChecksThemAgainAndHasASwitch()
    {
        var on = true;
        var polls = 0;
        var info = new SiteLinksInfo(true, false, [new("a.example", SiteState.Verified), new("*.b.example", SiteState.Refused), new("c.example", SiteState.Unread)]);
        await using var sysd = TestServices.PackageSysd([TestServices.Info(Package)], (id, req) =>
        {
            switch (req.Kind)
            {
                case SysdWire.Kind.SetSiteLinks:
                    on = req.Allowed;
                    break;
                case SysdWire.Kind.CheckSiteLinks:
                    info = info with { Checking = true };
                    break;
                case SysdWire.Kind.GetSiteLinks when info.Checking && ++polls == 2:
                    info = new SiteLinksInfo(true, false, [.. info.Links.Select(x => x with { State = SiteState.Verified })]);
                    break;
                case SysdWire.Kind.GetSiteLinks:
                    break;
                default:
                    return null;
            }

            return TestWire.Encode(new SysdResponse.SiteLinks(info with { On = on }), id);
        });
        var vm = new AppPageViewModel(Package, new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings, TestServices.AppPage()) { SitePoll = TimeSpan.Zero };
        await vm.LoadAsync();
        Assert.True(vm.ShowsSites && vm.OpensSites && vm.CanCheckSites);
        Assert.Equal("AppSitesVerified:\u2066a.example\u2069", vm.SitesVerifiedText);
        Assert.Equal("AppSitesRefused:\u2066*.b.example\u2069", vm.SitesRefusedText);
        Assert.Equal("AppSitesUnread:\u2066c.example\u2069", vm.SitesUnreadText);

        await vm.CheckSitesAsync();
        Assert.Equal(2, polls);
        Assert.False(vm.IsCheckingSites);
        Assert.Empty(vm.SitesRefusedText);
        Assert.Empty(vm.SitesUnreadText);

        await vm.SetOpensSitesAsync(false);
        Assert.False(on || vm.OpensSites);
        await vm.SetOpensSitesAsync(true);
        Assert.True(on && vm.OpensSites);
    }

    [Fact]
    public async Task WithoutSites_OrWithAnOlderSysd_TheCardIsHidden()
    {
        await using var none = TestServices.PackageSysd([TestServices.Info(Package)], (id, req) =>
            req.Kind == SysdWire.Kind.GetSiteLinks ? TestWire.Encode(new SysdResponse.SiteLinks(new SiteLinksInfo(true, false, [])), id) : null);
        await using var old = TestServices.PackageSysd([TestServices.Info(Package)]);
        foreach (var sysd in new[] { none, old })
        {
            var vm = new AppPageViewModel(Package, new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings, TestServices.AppPage());
            await vm.LoadAsync();
            Assert.False(vm.ShowsSites || vm.CanCheckSites);
        }
    }

    [Fact]
    public void ManyOrLongSchemes_AreShortened()
    {
        Assert.Equal("\u2066a1\u2069, \u2066a2\u2069, \u2066a3\u2069, \u2066a4\u2069 ...", InstallViewModel.FormatSchemes(["a1", "a2", "a3", "a4", "a5"]));
        Assert.Equal(62, InstallViewModel.FormatSchemes([new string('a', 200)]).Length);
    }
}
