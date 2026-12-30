using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Tests;

/// <summary>An app's own proxy and network adapter on its page (ADR 0250).</summary>
public sealed class AppNetworkTests
{
    private const string Package = "com.example.app";

    private static readonly AppNetworkInfo Plain = new(
        ProxyMode.Windows, string.Empty, 0, string.Empty, false, string.Empty, string.Empty, false, true,
        [new("{1}", "Wi-Fi"), new("{2}", "Cable")]);

    /// <summary>A sysd that keeps the choice as the real one does, and what was asked of it.</summary>
    private sealed class World(AppNetworkInfo info)
    {
        public AppNetworkInfo Info { get; set; } = info;

        public List<SysdRequest> Changes { get; } = [];

        public bool Refuses { get; set; }

        public byte[]? Answer(uint id, SysdRequest req)
        {
            switch (req.Kind)
            {
                case SysdWire.Kind.GetAppNetwork:
                    break;
                case SysdWire.Kind.SetAppProxy or SysdWire.Kind.SetAppAdapter when Refuses:
                    return TestWire.Encode(new SysdResponse.Error(SysdErrorCode.Internal, "no"), id);
                case SysdWire.Kind.SetAppProxy:
                    Changes.Add(req);
                    var p = req.Proxy!;
                    var same = (p.Kind, p.Host, p.Port, p.User) == (Info.Kind, Info.Host, Info.Port, Info.User);
                    Info = Info with
                    {
                        Mode = p.Mode, Host = p.Host, Port = p.Port, User = p.User, Kind = p.Kind, All = p.All,
                        HasPassword = p.Password is { Length: > 0 } || (p.Password is null && same && Info.HasPassword),
                    };
                    break;
                case SysdWire.Kind.SetAppAdapter:
                    Changes.Add(req);
                    var a = Info.Adapters.FirstOrDefault(x => x.Id == req.Adapter);
                    Info = Info with
                    {
                        Adapter = req.Adapter!, AdapterName = a?.Name ?? Info.AdapterName, FallBack = req.Allowed, Connected = a is not null || req.Adapter == string.Empty,
                    };
                    break;
                default:
                    return null;
            }

            return TestWire.Encode(new SysdResponse.AppNetwork(Info), id);
        }

        public AppPageViewModel Page(FakeSysd sysd) =>
            new(Package, new ServiceConnection(sysd.Client(), new FakeHost(true)), new KeyStrings(), TestServices.AppPage());
    }

    private static FakeSysd Sysd(World w) => TestServices.PackageSysd([TestServices.Info(Package)], (id, req) => w.Answer(id, req));

    [Fact]
    public async Task AnOwnProxy_IsSentOnceSaved_AndItsPasswordIsNeverShown()
    {
        var w = new World(Plain);
        await using var sysd = Sysd(w);
        var vm = w.Page(sysd);
        await vm.LoadAsync();
        Assert.True(vm.ShowsNetwork && vm.CanChangeNetwork);
        Assert.Equal(0, vm.ProxyIndex);
        Assert.False(vm.ShowsProxyFields);

        await vm.SetProxyIndexAsync(2);
        Assert.True(vm.ShowsProxyFields);
        Assert.Equal("AppProxyNotSaved", vm.ProxyProblemText);
        Assert.Empty(w.Changes);

        foreach (var (host, port) in new[] { ("", "3128"), ("proxy.example", ""), ("proxy.example", "0"), ("proxy.example", "65536"), ("proxy.example", "-1"), ("proxy.example", "x") })
        {
            (vm.ProxyHost, vm.ProxyPort) = (host, port);
            await vm.SaveProxyAsync();
            Assert.Equal("AppProxyInvalid", vm.Notice?.Message);
            Assert.Empty(w.Changes);
        }

        (vm.ProxyHost, vm.ProxyPort, vm.ProxyUser, vm.ProxyPassword) = (" proxy.example ", "3128", "me", "s3cret");
        await vm.SaveProxyAsync();
        Assert.Equal(new AppProxy(ProxyMode.Own, "proxy.example", 3128, "me", "s3cret"), Assert.Single(w.Changes).Proxy);
        Assert.DoesNotContain("s3cret", w.Changes[0].ToString());
        Assert.Equal("AppProxySavedTitle", vm.Notice?.Title);
        Assert.Empty(vm.ProxyPassword);
        Assert.Equal("AppProxyPasswordKept", vm.ProxyPasswordHint);
        Assert.Empty(vm.ProxyProblemText);

        // The same proxy again keeps the password; another one does not, and says so.
        await vm.SaveProxyAsync();
        Assert.Null(w.Changes[1].Proxy!.Password);
        Assert.True(w.Info.HasPassword);
        vm.ProxyHost = "other.example";
        await vm.SaveProxyAsync();
        Assert.Equal("AppProxyPasswordAgain", vm.Notice?.Message);

        // Another kind of proxy and the switch are the user's too, once saved.
        Assert.Equal((0, false), (vm.ProxyKindIndex, vm.ProxyAll));
        vm.ProxyPassword = "s3cret";
        await vm.SaveProxyAsync();
        (vm.ProxyKindIndex, vm.ProxyAll) = (1, true);
        Assert.False(w.Info.All);
        await vm.SaveProxyAsync();
        Assert.Equal((ProxyKind.Socks5, true, false), (w.Info.Kind, w.Info.All, w.Info.HasPassword));
        Assert.Equal("AppProxyPasswordAgain", vm.Notice?.Message);
        Assert.Equal((1, true), (vm.ProxyKindIndex, vm.ProxyAll));

        await vm.SetProxyIndexAsync(1);
        Assert.Equal((ProxyMode.None, false, false), (w.Info.Mode, w.Info.All, vm.ProxyAll));
        Assert.False(vm.ShowsProxyFields);
        await vm.SetProxyIndexAsync(0);
        Assert.Equal((0, ProxyMode.Windows), (vm.ProxyIndex, w.Info.Mode));
    }

    [Fact]
    public async Task AChoiceThatCannotBeRead_OrWasNotKept_IsSaid()
    {
        var w = new World(Plain with { Mode = ProxyMode.Unreadable });
        await using var sysd = Sysd(w);
        var vm = w.Page(sysd);
        await vm.LoadAsync();
        Assert.Equal(-1, vm.ProxyIndex);
        Assert.Equal("AppProxyUnreadable", vm.ProxyProblemText);
        w.Refuses = true;
        await vm.SetProxyIndexAsync(0);
        Assert.Equal("AppNetworkFailedTitle", vm.Notice?.Title);
        Assert.Equal(-1, vm.ProxyIndex);
        w.Refuses = false;
        await vm.SetProxyIndexAsync(0);
        Assert.Equal(0, vm.ProxyIndex);
        Assert.Empty(vm.ProxyProblemText);
    }

    [Fact]
    public async Task AnAdapterThatIsGone_IsSaid_AndAnotherIsUsedOnlyWhenTheUserSaysSo()
    {
        var w = new World(Plain);
        await using var sysd = Sysd(w);
        var vm = w.Page(sysd);
        await vm.LoadAsync();
        Assert.Equal(["AppAdapterAutomatic", "Wi-Fi", "Cable"], vm.AdapterNames);
        Assert.Equal(0, vm.AdapterIndex);
        Assert.False(vm.ShowsFallBack);

        // What is typed about the proxy stays.
        await vm.SetProxyIndexAsync(2);
        vm.ProxyHost = "half.typed";
        await vm.SetAdapterIndexAsync(2);
        Assert.Equal("half.typed", vm.ProxyHost);
        Assert.Equal(("{2}", false), (w.Info.Adapter, w.Info.FallBack));
        Assert.Equal(2, vm.AdapterIndex);
        Assert.Empty(vm.AdapterProblemText);

        w.Info = w.Info with { Adapters = [new("{1}", "Wi-Fi")], Connected = false };
        await vm.LoadNetworkAsync();
        Assert.Equal(["AppAdapterAutomatic", "Wi-Fi", "AppAdapterNotConnected:Cable"], vm.AdapterNames);
        Assert.Equal(2, vm.AdapterIndex);
        Assert.Equal("AppAdapterGone", vm.AdapterProblemText);
        await vm.SetFallsBackAsync(true);
        Assert.Equal(("{2}", true), (w.Info.Adapter, w.Info.FallBack));
        Assert.Equal("AppAdapterGoneFallsBack", vm.AdapterProblemText);

        await vm.SetAdapterIndexAsync(0);
        Assert.Equal(string.Empty, w.Info.Adapter);
        Assert.False(vm.ShowsFallBack);
    }

    [Fact]
    public async Task WithAnOlderSysd_TheCardsAreHidden()
    {
        await using var sysd = TestServices.PackageSysd([TestServices.Info(Package)]);
        var vm = new World(Plain).Page(sysd);
        await vm.LoadAsync();
        Assert.False(vm.ShowsNetwork || vm.CanChangeNetwork);
    }
}
