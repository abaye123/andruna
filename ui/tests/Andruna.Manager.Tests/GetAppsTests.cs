using System.Net;
using System.Text.Json;
using Andruna.Manager.Core.Platform;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.Updates;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Tests;

/// <summary>Where to get apps: Aurora Store from its developers' releases, installed only when it is theirs (ADR 0244).</summary>
public sealed class GetAppsTests : IDisposable
{
    private const string Hash = "551ebd2299b8146144a3a3907c46c0ee";
    private static readonly KeyStrings Strings = new();
    private readonly string _dir = Directory.CreateTempSubdirectory("andruna-tests-aurora-").FullName;

    /// <summary>A release's text as the project writes it (4.8.6).</summary>
    private static string Description(string version) =>
        $"**Changelog : v{version} (78)**\n- Translation updates\n\n"
        + $"[AuroraStore-hw-{version}.apk](/uploads/06a9c43e6c4c33e6d2e190a398af2b7c/AuroraStore-hw-{version}.apk)\n\n"
        + $"[AuroraStore-{version}.apk](/uploads/{Hash}/AuroraStore-{version}.apk)\n\n"
        + $"[AuroraStore-preload-{version}.apk](/uploads/a8461360d187245d0c100a3a7d63b025/AuroraStore-preload-{version}.apk)";

    private static string List(params string[] descriptions) =>
        JsonSerializer.Serialize(descriptions.Select(d => new { tag_name = "x", description = d }));

    public void Dispose() => Directory.Delete(_dir, recursive: true);

    [Fact]
    public void TheNewestReleaseWithTheAppForPhones_IsTaken()
    {
        var r = AuroraStore.Parse(List("no files yet", Description("4.8.6"), Description("4.8.5")));
        Assert.Equal(new AuroraRelease("4.8.6", new Uri($"https://gitlab.com/-/project/6922885/uploads/{Hash}/AuroraStore-4.8.6.apk")), r);
    }

    [Theory]
    [InlineData("<html>blocked</html>")]
    [InlineData("{}")]
    [InlineData("[]")]
    [InlineData("[1, {\"description\": null}]")]
    public void WhatIsNoReleaseList_GivesNone(string text) => Assert.Null(AuroraStore.Parse(text));

    [Theory]
    [InlineData("(https://evil.example/uploads/551ebd2299b8146144a3a3907c46c0ee/AuroraStore-4.8.6.apk)")]
    [InlineData("(/uploads/../../x/AuroraStore-4.8.6.apk)")]
    [InlineData("(/uploads/551ebd2299b8146144a3a3907c46c0ee/AuroraStore-hw-4.8.6.apk)")]
    [InlineData("(/uploads/551ebd2299b8146144a3a3907c46c0ee/AuroraStore-4.8.6.apk.exe)")]
    public void AnotherAddress_IsNotTaken(string link) => Assert.Null(AuroraStore.Parse(List("[x]" + link)));

    private static HttpResponseMessage Ok(byte[] body, string type) => new(HttpStatusCode.OK)
    {
        Content = new ByteArrayContent(body) { Headers = { ContentType = new(type) } },
    };

    private static AuroraStore Store(Func<HttpResponseMessage> list, Func<HttpResponseMessage>? apk = null, List<Uri>? asked = null) => new(
        new HttpClient(new FakeHttpHandler((req, _) =>
        {
            asked?.Add(req.RequestUri!);
            return Task.FromResult(req.RequestUri == AuroraStore.Releases ? list() : apk!());
        })));

    private static HttpResponseMessage GoodList() => Ok(System.Text.Encoding.UTF8.GetBytes(List(Description("4.8.6"))), "application/json");

    [Fact]
    public async Task ItDownloadsTheFile()
    {
        var asked = new List<Uri>();
        var last = 0.0;
        var bytes = Enumerable.Range(0, 200_000).Select(i => (byte)i).ToArray();
        var r = await Store(GoodList, () => Ok(bytes, "application/octet-stream"), asked).DownloadAsync(_dir, p => last = p, default);
        Assert.Equal(UpdateFailure.None, r.Failure);
        Assert.Equal(bytes, await File.ReadAllBytesAsync(r.Path!));
        Assert.Equal(1.0, last);
        Assert.Equal(2, asked.Count);
        Assert.Equal("gitlab.com", asked[1].Host);
    }

    [Fact]
    public async Task AFiltersAnswer_IsNotAFile()
    {
        var page = () => Ok("<html>"u8.ToArray(), "text/html");
        Assert.Equal(UpdateFailure.Blocked, (await Store(page).DownloadAsync(_dir, _ => { }, default)).Failure);
        Assert.Equal(UpdateFailure.Blocked, (await Store(GoodList, page).DownloadAsync(_dir, _ => { }, default)).Failure);
        Assert.Equal(UpdateFailure.Blocked, (await Store(() => new((HttpStatusCode)418)).DownloadAsync(_dir, _ => { }, default)).Failure);
        Assert.Equal(UpdateFailure.Server, (await Store(GoodList, () => new(HttpStatusCode.NotFound)).DownloadAsync(_dir, _ => { }, default)).Failure);
        Assert.Empty(Directory.GetFiles(_dir));
    }

    private static FakeSysd Sysd(string package, string signer, Func<bool>? installed = null) => new((id, req) => req.Kind switch
    {
        SysdWire.Kind.InspectPackage => TestWire.Encode(
            new SysdResponse.Details(new PackageDetails(package, 78, "4.8.6", "Aurora Store", 23, 36, signer, 3, [], [], string.Empty, 0, string.Empty)), id),
        _ => FakeSysd.Answer(id, req, installed?.Invoke() == true ? [AuroraStore.App.Package] : []),
    });

    [Theory]
    [InlineData("com.aurora.store", true, InstallStage.Confirm)]
    [InlineData("com.aurora.store", false, InstallStage.Failed)]
    [InlineData("com.example.other", true, InstallStage.Failed)]
    public async Task OnlyTheDevelopersOwnApp_CanBeInstalled(string package, bool theirs, InstallStage stage)
    {
        await using var sysd = Sysd(package, theirs ? AuroraStore.App.SignerSha256.ToUpperInvariant() : new string('a', 64));
        var vm = new InstallViewModel(["x.apk"], new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings, "en-US") { Expected = AuroraStore.App };
        await vm.InspectAsync();
        Assert.Equal(stage, vm.Stage);
        Assert.Equal(stage == InstallStage.Confirm, vm.CanInstall);
        Assert.Equal(stage == InstallStage.Confirm ? null : "InstallNotExpected", vm.Problem?.Message);
    }

    [Fact]
    public async Task TheButton_InstallsThenOpens_AndLeavesNoFile()
    {
        var installed = false;
        string? file = null;
        var launcher = new RecordingLauncher();
        await using var sysd = Sysd("com.aurora.store", AuroraStore.App.SignerSha256, () => installed);
        var vm = new GetAppsViewModel(
            Store(GoodList, () => Ok([1, 2, 3], "application/octet-stream")),
            new ServiceConnection(sysd.Client(), new FakeHost(true)),
            Strings,
            launcher,
            (path, app) =>
            {
                Assert.True(File.Exists(path));
                Assert.Equal(AuroraStore.App, app);
                file = path;
                installed = true;
                return Task.CompletedTask;
            });
        await vm.LoadAsync();
        Assert.Equal("GetAppsAuroraInstall", vm.ActionText);
        await vm.AuroraAsync();
        Assert.NotNull(file);
        Assert.False(Directory.Exists(Path.GetDirectoryName(file)));
        Assert.True(vm.IsInstalled && vm.IsIdle);
        await vm.AuroraAsync();
        Assert.Single(launcher.Opened);
        Assert.Null(vm.Notice);
    }

    [Fact]
    public async Task ACancelledDownload_SaysNothing_AFailedOneDoes()
    {
        await using var sysd = Sysd("com.aurora.store", string.Empty);
        var service = new ServiceConnection(sysd.Client(), new FakeHost(true));
        var http = new HttpClient(new FakeHttpHandler(async (_, cancel) =>
        {
            await Task.Delay(Timeout.Infinite, cancel);
            return new(HttpStatusCode.OK);
        }));
        var vm = new GetAppsViewModel(new AuroraStore(http), service, Strings, new RecordingLauncher(), (_, _) => throw new InvalidOperationException());
        var run = vm.AuroraAsync();
        Assert.True(vm.IsDownloading);
        vm.Cancel();
        await run;
        Assert.True(vm.IsIdle);
        Assert.Null(vm.Notice);

        var stalled = new GetAppsViewModel(new AuroraStore(http, TimeSpan.FromMilliseconds(50)), service, Strings, new RecordingLauncher(), (_, _) => throw new InvalidOperationException());
        await stalled.AuroraAsync();
        Assert.Equal("GetAppsFailNetwork", stalled.Notice?.Message);
    }
}
