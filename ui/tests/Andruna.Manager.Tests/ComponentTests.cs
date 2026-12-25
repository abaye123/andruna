using System.IO.Compression;
using System.Runtime.CompilerServices;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;
using Andruna.Manager.Core.Components;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.Updates;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Tests;

/// <summary>Signs lists as the maintainer does (signtool, installer/components/README.md), with certificates of this run.</summary>
public sealed class CatalogueSigner : IDisposable
{
    private readonly string _work = Directory.CreateTempSubdirectory("andruna-tests-sign-").FullName;
    private readonly string _ours;
    private readonly string _other;

    public CatalogueSigner()
    {
        (Pin, _ours) = StandInInstallers.NewCertificate(_work, "ours");
        (_, _other) = StandInInstallers.NewCertificate(_work, "other");
    }

    public PinnedSigner Pin { get; }

    public byte[] Sign(byte[] content, bool other = false)
    {
        var folder = Directory.CreateDirectory(Path.Combine(_work, Guid.NewGuid().ToString("N"))).FullName;
        var file = Path.Combine(folder, "catalogue.json");
        File.WriteAllBytes(file, content);
        StandInInstallers.Run(
            StandInInstallers.SignTool(), "sign", "/q", "/f", other ? _other : _ours, "/p", "test", "/fd", "sha256", "/p7", folder, "/p7co", "1.2.840.113549.1.7.1", "/p7ce", "Embedded", file);
        return File.ReadAllBytes(file + ".p7");
    }

    public void Dispose() => Directory.Delete(_work, recursive: true);
}

/// <summary>
/// Extra components (ADR 0286), through the production code: a real HTTP
/// server, real zips and signatures, the real sysd client and install view
/// model. Only sysd is a stand-in, and an "APK" is a line of text it reads.
/// </summary>
public sealed class ComponentTests : IClassFixture<CatalogueSigner>, IAsyncDisposable
{
    private const string Signer = "5f6613b92d5eda8ba7a0a6909696bec7dd6235d8ba73fe3faabd0f9685f0059f";
    private const string GoogleSigner = "f0fd6c5b410f25cb25c3b53346c8972fae30f8ee7411df910480ad6b2d60db83";
    private static readonly KeyStrings Strings = new();

    private readonly CatalogueSigner _signer;
    private readonly string _dir = Directory.CreateTempSubdirectory("andruna-tests-components-").FullName;
    private readonly UpdateServer _server = new();
    private readonly FakeSysd _sysd;
    private readonly HttpClient _http = UpdateHttp.NewHttpClient();
    private readonly Dictionary<string, (ulong Version, string Signer)> _apps = [];
    private readonly List<string> _dialogs = [];
    private readonly List<string> _uninstalled = [];
    private readonly HashSet<string> _keeps = [];
    private readonly List<string> _dataKept = [];
    private readonly HashSet<string> _keptData = [];
    private bool _breaksWait;
    private Func<string, bool> _userSays = _ => true;
    private string _installing = string.Empty;
    private ComponentFolder? _folder;
    private long _free = long.MaxValue;

    public ComponentTests(CatalogueSigner signer)
    {
        _signer = signer;
        _sysd = new FakeSysd((id, req) => Answer(id, req));
    }

    public async ValueTask DisposeAsync()
    {
        _folder?.Dispose();
        _http.Dispose();
        _server.Dispose();
        await _sysd.DisposeAsync();
        Directory.Delete(_dir, recursive: true);
    }

    // --- the stand-in sysd ---

    private byte[]? Answer(uint id, SysdRequest req)
    {
        lock (_apps)
        {
            return req.Kind switch
            {
                SysdWire.Kind.ListPackageInfo => TestWire.Encode(new SysdResponse.PackageInfos(
                    [.. _apps.Select(a => new PackageInfo(a.Key, a.Key, a.Value.Version, "1", string.Empty, string.Empty, [], 0, 0, string.Empty))]), id),
                SysdWire.Kind.InspectPackage => TestWire.Encode(new SysdResponse.Details(Read(req.Paths![0])), id),
                SysdWire.Kind.BeginInstall => Begin(req.Paths![0], id),
                SysdWire.Kind.WaitInstall => _breaksWait ? null : Install(id),
                SysdWire.Kind.UninstallPackage => Uninstall(req.Package!, req.KeepData, id),
                _ => FakeSysd.Answer(id, req, []),
            };
        }
    }

    private PackageDetails Read(string apk)
    {
        var parts = File.ReadAllText(apk).Split('|');
        return new PackageDetails(
            parts[0], ulong.Parse(parts[1]), "1", parts[0], 21, 34, parts[2], 3, [], [], string.Empty, _apps.TryGetValue(parts[0], out var a) ? a.Version : 0, string.Empty);
    }

    private byte[] Begin(string apk, uint id)
    {
        _installing = apk;
        return TestWire.Encode(new SysdResponse.InstallBegun(1), id);
    }

    private byte[] Install(uint id)
    {
        var d = Read(_installing);
        _apps[d.Package] = (d.VersionCode, d.SignerSha256);
        return TestWire.Encode(new SysdResponse.Installed(new InstallOutcome(d.Package, d.VersionCode, "1", d.InstalledVersionCode > 0, CompileStatus.Compiled, string.Empty, 1)), id);
    }

    private byte[] Uninstall(string package, bool keepData, uint id)
    {
        if (_keeps.Contains(package))
        {
            return TestWire.Encode(new SysdResponse.Error(SysdErrorCode.Internal, "in use"), id);
        }

        _uninstalled.Add(package);
        if (keepData)
        {
            _dataKept.Add(package);
        }

        _apps.Remove(package);
        return TestWire.Encode(new SysdResponse.Uninstalled(), id);
    }

    /// <summary>The install dialog without its window: the real view model, and a user who answers.</summary>
    private async Task<InstallEnd> Dialog(IReadOnlyList<string> files, Core.Platform.ExpectedApp app)
    {
        lock (_dialogs)
        {
            _dialogs.Add(app.Package);
        }

        var vm = new InstallViewModel(files, new ServiceConnection(_sysd.Client(), new FakeHost(true)), Strings, "en-US") { Expected = app, WaitMs = 10 };
        await vm.InspectAsync();
        if (_userSays(app.Package))
        {
            await vm.InstallAsync();
        }

        return new InstallEnd(vm.Outcome, vm.IsOutcomeUnknown);
    }

    // --- packages ---

    private static string Sha(byte[] b) => Convert.ToHexStringLower(SHA256.HashData(b));

    private static byte[] Apk(string package, int version = 1, string signer = Signer) => Encoding.UTF8.GetBytes($"{package}|{version}|{signer}");

    private static byte[] Zip(params (string Name, byte[] Bytes)[] files)
    {
        using var memory = new MemoryStream();
        using (var zip = new ZipArchive(memory, ZipArchiveMode.Create, leaveOpen: true))
        {
            foreach (var (name, bytes) in files)
            {
                using var entry = zip.CreateEntry(name).Open();
                entry.Write(bytes);
            }
        }

        return memory.ToArray();
    }

    private static JsonObject Text(string text) => new() { ["en"] = text, ["he"] = text + " he" };

    /// <summary>An entry with an app for each name, and its zip on the server.</summary>
    private JsonObject Package(string id, string[] apps, string version = "1.0.0", int code = 1, int filler = 0, byte[]? zip = null)
    {
        var files = apps.Select((a, i) => (Name: $"app{i}.apk", Bytes: Apk(a, code))).Append(("LICENSE.txt", RandomNumberGenerator.GetBytes(100 + filler))).ToArray();
        zip ??= Zip(files);
        _server.Put($"/c/{id}-{version}.zip", zip);
        return new JsonObject
        {
            ["id"] = id,
            ["version"] = version,
            ["min_andruna"] = "0.1.0-alpha.6",
            ["name"] = Text(id),
            ["description"] = Text("about " + id),
            ["licences"] = new JsonArray(new JsonObject { ["id"] = "MIT", ["url"] = "https://example.org/licence" }),
            ["source"] = "https://example.org/source",
            ["file"] = $"{id}-{version}.zip",
            ["size"] = zip.Length,
            ["sha256"] = Sha(zip),
            ["contents"] = new JsonArray([.. files.Select(f => new JsonObject { ["name"] = f.Item1, ["size"] = f.Item2.Length, ["sha256"] = Sha(f.Item2) })]),
            ["steps"] = new JsonArray([.. apps.Select((a, i) => new JsonObject { ["step"] = "install", ["package"] = a, ["signer"] = Signer, ["files"] = new JsonArray($"app{i}.apk") })]),
        };
    }

    private static byte[] Json(long serial, params JsonObject[] packages) => Encoding.UTF8.GetBytes(new JsonObject
    {
        ["format"] = "andruna-components",
        ["format_version"] = 1,
        ["serial"] = serial,
        ["packages"] = new JsonArray([.. packages.Select(p => p.DeepClone())]),
    }.ToJsonString());

    private void Publish(long serial, params JsonObject[] packages) => _server.Put("/c/catalogue.json.p7", _signer.Sign(Json(serial, packages)));

    private static ComponentCatalogue Parsed(params JsonObject[] packages) => ComponentCatalogue.Parse(Json(1, packages), "0.1.0-alpha.6")!;

    // --- the manager ---

    /// <summary>A manager's start: a new service on the same folder.</summary>
    private ComponentService Start()
    {
        _folder?.Dispose();
        _folder = new ComponentFolder(Path.Combine(_dir, "components"));
        var options = new ComponentOptions(new ComponentSource(new Uri(_server.Address + "c/catalogue.json.p7"), [_signer.Pin]) { AllowLoopback = true }, _folder, "0.1.0-alpha.6")
        {
            FreeSpace = _ => _free,
            InstalledApks = InstalledApks,
            HasKeptData = _keptData.Contains,
        };
        var service = new ComponentService(options, new UpdateHttp(_http, TimeSpan.FromSeconds(20)), _sysd.Client(), Dialog);
        Assert.Equal(ComponentFailure.None, service.Open());
        return service;
    }

    private IReadOnlyList<string> InstalledApks(string package)
    {
        lock (_apps)
        {
            var path = Path.Combine(_dir, package + ".apk");
            File.WriteAllBytes(path, Apk(package, (int)_apps[package].Version, _apps[package].Signer));
            return [path];
        }
    }

    private async Task<(ComponentService Service, IReadOnlyList<ComponentPackage> Packages)> LoadedAsync()
    {
        var s = Start();
        var r = await s.LoadAsync(default);
        Assert.Equal((ComponentFailure.None, null), (r.Failure, r.Detail));
        return (s, r.Catalogue!.Packages);
    }

    private static Task<ComponentResult> Install(ComponentService s, ComponentPackage p, CancellationToken cancel = default) => s.InstallAsync(p, _ => { }, cancel);

    private ComponentsViewModel Page(ComponentService s, bool offered = true) =>
        new(s, new ServiceConnection(_sysd.Client(), new FakeHost(true)), Strings, "en-US", offered);

    /// <summary>Nothing was installed, no dialog came, and only the state and the lock are in the folder.</summary>
    private void NothingHappened()
    {
        Assert.Empty(_apps);
        Assert.Empty(_dialogs);
        Assert.Equal(["lock", "state.json"], Directory.EnumerateFileSystemEntries(Path.Combine(_dir, "components")).Select(Path.GetFileName).Order());
    }

    // --- the address and the list ---

    [Fact]
    public async Task WithoutAnAddress_NothingIsContacted_AndThePageSaysSo()
    {
        Assert.Null(ComponentSource.Product.Catalogue);
        using var folder = new ComponentFolder(Path.Combine(_dir, "none"));
        using var http = new HttpClient(new FakeHttpHandler((_, _) => throw new InvalidOperationException("contacted")));
        var service = new ComponentService(new ComponentOptions(ComponentSource.Product, folder, "0.1.0"), new UpdateHttp(http), _sysd.Client(), Dialog);
        var page = Page(service, offered: false);
        await page.LoadAsync();
        Assert.Equal(new CatalogueResult(ComponentFailure.None), await service.LoadAsync(default));
        Assert.False(page.HasNotice);
        Assert.Empty(page.Items);
        Assert.Equal("ComponentsNone", page.EmptyText);
    }

    [Fact]
    public async Task OnlyHttps_InTheProduct()
    {
        using var folder = new ComponentFolder(Path.Combine(_dir, "http"));
        var source = new ComponentSource(new Uri(_server.Address + "c/catalogue.json.p7"), [_signer.Pin]);
        var service = new ComponentService(new ComponentOptions(source, folder, "0.1.0"), new UpdateHttp(_http), _sysd.Client(), Dialog);
        service.Open();
        Assert.Equal(ComponentFailure.Untrusted, (await service.LoadAsync(default)).Failure);
        Assert.Empty(_server.Requests);
    }

    [Theory]
    [InlineData(0)]
    [InlineData(1)]
    [InlineData(3)]
    public async Task TheList_ShowsEveryPackage(int count)
    {
        Publish(1, [.. Enumerable.Range(0, count).Select(i => Package($"p{i}", [$"org.example.a{i}"]))]);
        var page = Page(Start());
        await page.LoadAsync();
        Assert.False(page.HasNotice);
        Assert.Equal(Enumerable.Range(0, count).Select(i => $"p{i}"), page.Items.Select(i => i.Id));
        Assert.All(page.Items, i => Assert.Equal((ComponentStatus.Available, "ComponentsInstall"), (i.Status, i.ActionText)));
        Assert.Equal(count == 0 ? "ComponentsNone" : string.Empty, page.EmptyText);

        // Showing the list downloads no package, and says nothing about the user.
        var request = Assert.Single(_server.Requests);
        Assert.Equal(["Accept", "Host", "User-Agent"], request.Headers.Keys.Order());
    }

    [Fact]
    public async Task AListOfAnotherSigner_Changed_OrUnsigned_IsRefused()
    {
        var json = Json(1, Package("p", ["org.example.a"]));
        var signed = _signer.Sign(json);
        var changed = (byte[])signed.Clone();
        changed[signed.AsSpan().IndexOf("org.example.a"u8)] ^= 1;
        var s = Start();
        foreach (var list in new[] { _signer.Sign(json, other: true), changed, json, signed[..^20] })
        {
            _server.Put("/c/catalogue.json.p7", list);
            var r = await s.LoadAsync(default);
            Assert.Equal((ComponentFailure.Untrusted, null), (r.Failure, r.Catalogue));
        }

        _server.Put("/c/catalogue.json.p7", signed);
        Assert.Equal(ComponentFailure.None, (await s.LoadAsync(default)).Failure);
    }

    [Fact]
    public async Task AnOlderList_IsRefused_AlsoAfterARestart()
    {
        Publish(5);
        await LoadedAsync();
        Publish(4, Package("old", ["org.example.a"]));
        Assert.Equal(ComponentFailure.OlderList, (await Start().LoadAsync(default)).Failure);
    }

    [Theory]
    [InlineData("{}")]
    [InlineData("""{"format":"other","format_version":1,"serial":1,"packages":[]}""")]
    [InlineData("""{"format":"andruna-components","format_version":2,"serial":1,"packages":[]}""")]
    [InlineData("""{"format":"andruna-components","format_version":1,"serial":0,"packages":[]}""")]
    [InlineData("""{"format":"andruna-components","format_version":1,"serial":1,"packages":[],"more":1}""")]
    [InlineData("""{"format":"andruna-components","format_version":1,"serial":1,"packages":null}""")]
    [InlineData("<html>")]
    public void WhatIsNoList_IsNotRead(string json) => Assert.Null(ComponentCatalogue.Parse(Encoding.UTF8.GetBytes(json), "0.1.0"));

    [Fact]
    public async Task Offline_TheListFails_AndWhatIsInstalledIsShown()
    {
        Publish(1, Package("p", ["org.example.a"]));
        var (s, packages) = await LoadedAsync();
        await Install(s, packages[0]);
        _server.Dispose();
        var page = Page(Start());
        await page.LoadAsync();
        Assert.Equal("ComponentsFailNetwork", page.Notice!.Message);
        var item = Assert.Single(page.Items);
        Assert.Equal((ComponentStatus.Installed, true, string.Empty), (item.Status, item.ShowsRemove, item.ActionText));
    }

    [Theory]
    [InlineData(200, "text/html", ComponentFailure.Blocked)]
    [InlineData(404, "text/plain", ComponentFailure.Server)]
    [InlineData(500, "text/plain", ComponentFailure.Server)]
    [InlineData(403, "text/plain", ComponentFailure.Blocked)]
    public async Task AnotherAnswer_IsNamed(int status, string type, ComponentFailure expected)
    {
        _server.Instead = (status, type, "x", string.Empty);
        Assert.Equal(expected, (await Start().LoadAsync(default)).Failure);
    }

    // --- the rules of an entry ---

    public static TheoryData<string, string> BrokenEntries => new()
    {
        { "id", "\"../x\"" },
        { "version", "\"one\"" },
        { "min_andruna", "\"\"" },
        { "licences", "[]" },
        { "licences", """[{"id":"MIT","url":"http://example.org"}]""" },
        { "source", "\"javascript:alert(1)\"" },
        { "file", "\"../p.zip\"" },
        { "file", "\"https://evil.example/p.zip\"" },
        { "file", "\"p.exe\"" },
        { "size", "0" },
        { "size", "5000000000" },
        { "sha256", "\"00\"" },
        { "contents", "[]" },
        { "contents", """[{"name":"../app0.apk","size":1,"sha256":"@"}]""" },
        { "contents", """[{"name":"app0.apk","size":1,"sha256":"@"},{"name":"APP0.apk","size":1,"sha256":"@"}]""" },
        { "contents", """[{"name":"app0.apk","size":1,"sha256":"@"},{"name":"nul.txt","size":1,"sha256":"@"}]""" },
        { "contents", """[{"name":"app0.apk","size":1,"sha256":"@"},{"name":"in-no-step.apk","size":1,"sha256":"@"}]""" },
        { "contents", """[{"name":"app0.apk","size":9000000000,"sha256":"@"}]""" },
        { "steps", "[]" },
        { "steps", """[{"step":"run","package":"org.example.a","signer":"@","files":["app0.apk"]}]""" },
        { "steps", """[{"step":"install","package":"org.example.a","signer":"@","files":["app0.apk"],"as":"admin"}]""" },
        { "steps", """[{"step":"install","package":"org.example.a","signer":"@","files":["LICENSE.txt"]}]""" },
        { "steps", """[{"step":"install","package":"org.example.a","signer":"","files":["app0.apk"]}]""" },
        { "unknown", "1" },
    };

    [Theory]
    [MemberData(nameof(BrokenEntries))]
    public void AnEntryThatBreaksARule_IsLeftOut_AndTheOthersStay(string field, string value)
    {
        var broken = Package("broken", ["org.example.a"]);
        broken[field] = JsonNode.Parse(value.Replace("@", new string('a', 64), StringComparison.Ordinal));
        var c = Parsed(Package("good", ["org.example.b"]), broken);
        Assert.Equal(["good"], c.Packages.Select(p => p.Id));
        Assert.Single(c.Refused);
        Assert.Empty(c.Newer);
    }

    [Theory]
    [InlineData("com.google.android.googlequicksearchbox", Signer)]
    [InlineData("com.google.android.tts", Signer)]
    [InlineData("com.google.android.gms", Signer)]
    [InlineData("com.Google.Android.gms", Signer)]
    [InlineData("com.android.vending", Signer)]
    [InlineData("org.example.a", GoogleSigner)]
    public void GooglesApps_AreRefused(string package, string signer)
    {
        var entry = Package("google", [package]);
        entry["steps"]![0]!["signer"] = signer;
        Assert.Contains("Google's", Assert.Single(Parsed(entry).Refused), StringComparison.Ordinal);
    }

    [Fact]
    public async Task APackageForANewerAndruna_IsNamed_ButNotOffered()
    {
        var p = Package("later", ["org.example.a"]);
        p["min_andruna"] = "9.0.0";
        p["steps"] = new JsonArray(new JsonObject { ["step"] = "of a later version" });
        Publish(1, p);
        var page = Page(Start());
        await page.LoadAsync();
        var item = Assert.Single(page.Items);
        Assert.Equal((ComponentStatus.NeedsNewerAndruna, string.Empty, false), (item.Status, item.ActionText, item.ShowsRemove));
        Assert.Contains("9.0.0", item.StatusText, StringComparison.Ordinal);
    }

    [Fact]
    public void AnIdTwice_IsLeftOut() => Assert.Single(Parsed(Package("p", ["org.example.a"]), Package("p", ["org.example.b"])).Packages);

    // --- installing ---

    [Fact]
    public async Task OnePackage_WithSeveralApps_IsInstalled_AndRemembered()
    {
        Publish(1, Package("p", ["org.example.a", "org.example.b"]), Package("q", ["org.example.c"]));
        var (s, packages) = await LoadedAsync();
        long last = 0;
        var r = await s.InstallAsync(packages[0], b => last = b, default);
        Assert.Equal((ComponentFailure.None, null), (r.Failure, r.Detail));
        Assert.Equal(packages[0].Size, last);
        Assert.Equal(["org.example.a", "org.example.b"], _dialogs);
        Assert.Equal(["org.example.a", "org.example.b"], _apps.Keys.Order());

        // After a restart: known, and nothing of the download is left.
        s = Start();
        var c = Assert.Single(s.State.Installed);
        Assert.Equal(("p", "1.0.0"), (c.Id, c.Version));
        Assert.Null(s.State.Unfinished);
        Assert.Equal(["lock", "state.json"], Directory.EnumerateFileSystemEntries(Path.Combine(_dir, "components")).Select(Path.GetFileName).Order());
    }

    [Fact]
    public async Task TheSameInstallTwice_DownloadsAndAsksOnce()
    {
        Publish(1, Package("p", ["org.example.a"]));
        var (s, packages) = await LoadedAsync();
        Assert.Equal(ComponentFailure.None, (await Install(s, packages[0])).Failure);
        Assert.Equal(ComponentFailure.None, (await Install(s, packages[0])).Failure);
        Assert.Single(_dialogs);
        Assert.Single(_server.Requests, r => r.Path.EndsWith(".zip", StringComparison.Ordinal));
    }

    [Fact]
    public async Task ThePage_StartsOneOperationAtATime()
    {
        Publish(1, Package("p", ["org.example.a"], filler: 300_000));
        var page = Page(Start());
        await page.LoadAsync();
        _server.HoldAfter = 100_000;
        var item = page.Items[0];
        var first = page.InstallAsync(item);
        await page.InstallAsync(item);
        Assert.True(item.IsWorking);
        Assert.False(item.ShowsAction);
        _server.Release.SetResult();
        await first;
        Assert.Single(_dialogs);
        Assert.Equal((ComponentStatus.Installed, false), (page.Items[0].Status, page.HasNotice));
    }

    [Fact]
    public async Task StoppedMidway_ThenContinued_AlsoAfterARestart()
    {
        Publish(1, Package("p", ["org.example.a"], filler: 2_000_000));
        var page = Page(Start());
        await page.LoadAsync();
        _server.HoldAfter = 500_000;
        var item = page.Items[0];
        var run = page.InstallAsync(item);
        // Progress is told after the bytes were written.
        Assert.True(SpinWait.SpinUntil(() => item.Progress > 0.1, 20_000));
        page.Stop();
        await run;
        Assert.False(page.HasNotice);
        Assert.Empty(_apps);
        Assert.Equal(("ComponentsContinue", true), (page.Items[0].ActionText, page.Items[0].ShowsDiscard));

        _server.HoldAfter = null;
        page = Page(Start());
        await page.LoadAsync();
        await page.InstallAsync(page.Items[0]);
        Assert.Equal(ComponentStatus.Installed, page.Items[0].Status);
        Assert.True(_server.Requests.Last().Headers.ContainsKey("Range"));
    }

    [Fact]
    public async Task AStoppedDownload_CanBeDeleted()
    {
        Publish(1, Package("p", ["org.example.a"], filler: 2_000_000));
        var (s, packages) = await LoadedAsync();
        _server.CutAfter = 500_000;
        Assert.Equal(ComponentFailure.Network, (await Install(s, packages[0])).Failure);
        Assert.True(s.Downloaded(packages[0]) > 0);
        s.Discard();
        Assert.Equal(0, s.Downloaded(packages[0]));
        NothingHappened();
    }

    [Fact]
    public async Task ABrokenConnection_IsContinued()
    {
        Publish(1, Package("p", ["org.example.a"], filler: 2_000_000));
        var (s, packages) = await LoadedAsync();
        _server.CutAfter = 500_000;
        Assert.Equal(ComponentFailure.Network, (await Install(s, packages[0])).Failure);
        Assert.Empty(_dialogs);
        Assert.Equal(ComponentFailure.None, (await Install(s, packages[0])).Failure);
        Assert.Single(_apps);
    }

    [Fact]
    public async Task AFileWithAnotherHash_IsDeleted()
    {
        var p = Package("p", ["org.example.a"]);
        p["sha256"] = new string('a', 64);
        Publish(1, p);
        var (s, packages) = await LoadedAsync();
        Assert.Equal(ComponentFailure.Corrupt, (await Install(s, packages[0])).Failure);
        NothingHappened();
    }

    [Fact]
    public async Task AFileOfAnotherLength_IsRefusedBeforeItComes()
    {
        var p = Package("p", ["org.example.a"]);
        p["size"] = (int)p["size"]! + 1;
        Publish(1, p);
        var (s, packages) = await LoadedAsync();
        Assert.Equal(ComponentFailure.Changed, (await Install(s, packages[0])).Failure);
        Assert.Empty(_apps);
        Assert.Empty(_dialogs);
    }

    public static TheoryData<string> BadZips => ["traversal", "absolute", "extra", "missing", "twice", "other bytes", "longer", "no zip"];

    [Theory]
    [MemberData(nameof(BadZips))]
    public async Task AZipThatIsNotAsListed_InstallsNothing(string what)
    {
        var apk = Apk("org.example.a");
        var licence = Encoding.UTF8.GetBytes("licence");
        var zip = what switch
        {
            "traversal" => Zip(("../app0.apk", apk), ("LICENSE.txt", licence)),
            "absolute" => Zip((@"C:\app0.apk", apk), ("LICENSE.txt", licence)),
            "extra" => Zip(("app0.apk", apk), ("LICENSE.txt", licence), ("setup.exe", licence)),
            "missing" => Zip(("app0.apk", apk)),
            "twice" => Zip(("app0.apk", apk), ("app0.apk", apk)),
            "other bytes" => Zip(("app0.apk", Apk("org.example.x")), ("LICENSE.txt", licence)),
            // A bomb: far more than the list says comes out of few bytes.
            "longer" => Zip(("app0.apk", new byte[50_000_000]), ("LICENSE.txt", licence)),
            _ => licence,
        };
        var p = Package("p", ["org.example.a"], zip: zip);
        p["contents"] = new JsonArray(
            new JsonObject { ["name"] = "app0.apk", ["size"] = apk.Length, ["sha256"] = Sha(apk) },
            new JsonObject { ["name"] = "LICENSE.txt", ["size"] = licence.Length, ["sha256"] = Sha(licence) });
        Publish(1, p);
        var (s, packages) = await LoadedAsync();
        Assert.Equal(ComponentFailure.BadPackage, (await Install(s, packages[0])).Failure);
        NothingHappened();
        Assert.Empty(Directory.EnumerateFiles(_dir, "*.apk", SearchOption.AllDirectories));
    }

    [Fact]
    public void ABomb_IsStoppedAtTheStatedSize()
    {
        using var endless = new MemoryStream(new byte[50_000_000]);
        using var to = new MemoryStream();
        Assert.Null(ComponentUnpacker.Hash(endless, to, 1000, default));
        Assert.Equal(0, to.Length);
        Assert.InRange(endless.Position, 1000, 1_000_000);
    }

    [Theory]
    [InlineData("org.example.other", Signer)]
    [InlineData("org.example.b", "aaaa3b92d5eda8ba7a0a6909696bec7dd6235d8ba73fe3faabd0f9685f0059f0")]
    public async Task AnApkThatIsNotTheListedApp_StopsBeforeTheFirstDialog(string package, string signer)
    {
        // The second app is wrong: the first must not be installed either.
        var a = Apk("org.example.a");
        var b = Apk(package, 1, signer);
        var p = Package("p", ["org.example.a", "org.example.b"], zip: Zip(("app0.apk", a), ("app1.apk", b)));
        p["contents"] = new JsonArray(
            new JsonObject { ["name"] = "app0.apk", ["size"] = a.Length, ["sha256"] = Sha(a) },
            new JsonObject { ["name"] = "app1.apk", ["size"] = b.Length, ["sha256"] = Sha(b) });
        Publish(1, p);
        var (s, packages) = await LoadedAsync();
        Assert.Equal(ComponentFailure.BadPackage, (await Install(s, packages[0])).Failure);
        NothingHappened();
    }

    [Fact]
    public async Task WithoutSpace_NothingIsDownloaded()
    {
        Publish(1, Package("p", ["org.example.a"]));
        var (s, packages) = await LoadedAsync();
        _free = ComponentService.Margin;
        Assert.Equal(ComponentFailure.NoSpace, (await Install(s, packages[0])).Failure);
        Assert.DoesNotContain(_server.Requests, r => r.Path.EndsWith(".zip", StringComparison.Ordinal));
        NothingHappened();
    }

    // --- half an install ---

    [Fact]
    public async Task WhenTheUserRefusesOneApp_WhatWasAddedGoes_AndWhatWasThereStays()
    {
        _apps["org.example.mine"] = (1, Signer);
        Publish(1, Package("p", ["org.example.mine", "org.example.a", "org.example.b"], code: 2));
        var (s, packages) = await LoadedAsync();
        _userSays = app => app != "org.example.b";
        Assert.Equal(ComponentFailure.NotInstalled, (await Install(s, packages[0])).Failure);
        Assert.Equal(["org.example.a"], _uninstalled);
        Assert.Equal(["org.example.mine"], _apps.Keys);
        Assert.Empty(s.State.Installed);
        Assert.Null(s.State.Unfinished);

        // The download is kept: saying yes later needs no second one.
        _userSays = _ => true;
        Assert.Equal(ComponentFailure.None, (await Install(s, packages[0])).Failure);
        Assert.Single(_server.Requests, r => r.Path.EndsWith(".zip", StringComparison.Ordinal));
    }

    [Fact]
    public async Task WhatCannotBeUndone_IsReported_AlsoAfterARestart_AndCanBeRemoved()
    {
        Publish(1, Package("p", ["org.example.a", "org.example.b"]), Package("q", ["org.example.c"]));
        var (s, packages) = await LoadedAsync();
        _userSays = app => app != "org.example.b";
        _keeps.Add("org.example.a");
        var r = await Install(s, packages[0]);
        Assert.Equal(ComponentFailure.HalfInstalled, r.Failure);
        Assert.Equal(["org.example.a"], r.Left);

        var page = Page(s = Start());
        await page.LoadAsync();
        Assert.Equal((ComponentStatus.Unfinished, true), (page.Items[0].Status, page.Items[0].ShowsRemove));

        // Another component would overwrite the only record of it.
        await page.InstallAsync(page.Items[1]);
        Assert.Equal("ComponentsFailOtherUnfinished", page.Notice!.Message);
        Assert.DoesNotContain("org.example.c", _apps.Keys);

        await page.RemoveAsync(page.Items[0], _ => Task.FromResult(true));
        Assert.Contains("org.example.a", page.Notice!.Message, StringComparison.Ordinal);
        Assert.NotNull(s.State.Unfinished);
        _keeps.Clear();
        await page.RemoveAsync(page.Items[0], _ => Task.FromResult(true));
        Assert.False(page.HasNotice);
        Assert.Empty(_apps);
        Assert.Null(s.State.Unfinished);
    }

    [Fact]
    public async Task StoppedBetweenTwoApps_TheNextInstallEndsIt()
    {
        Publish(1, Package("p", ["org.example.a", "org.example.b"]));
        var (s, packages) = await LoadedAsync();
        _userSays = app => app != "org.example.b" ? true : throw new InvalidOperationException("the manager ends here");
        await Assert.ThrowsAsync<InvalidOperationException>(() => Install(s, packages[0]));
        Assert.Equal(["org.example.a"], _apps.Keys);

        (s, packages) = await LoadedAsync();
        Assert.Equal("p", s.State.Unfinished!.Id);
        _dialogs.Clear();
        _userSays = _ => true;
        Assert.Equal(ComponentFailure.None, (await Install(s, packages[0])).Failure);

        // The first app is there already; it still counts as the component's own.
        Assert.Equal(["org.example.b"], _dialogs);
        Assert.Equal(["org.example.a", "org.example.b"], s.AppsToRemove("p")!.Select(a => a.Package));
    }

    [Fact]
    public async Task AnAppTheUserInstalledAfterACrash_IsNotUndone()
    {
        Publish(1, Package("p", ["org.example.a", "org.example.b"]));
        var (s, packages) = await LoadedAsync();
        _userSays = _ => throw new InvalidOperationException("the manager ends here");
        await Assert.ThrowsAsync<InvalidOperationException>(() => Install(s, packages[0]));
        Assert.Empty(_apps);

        // Neither the app that was asked about nor the other one, both installed by the user since.
        _apps["org.example.a"] = (1, Signer);
        (s, packages) = await LoadedAsync();
        _userSays = _ => false;
        var r = await Install(s, packages[0]);
        Assert.Equal(ComponentFailure.HalfInstalled, r.Failure);
        Assert.Equal(["org.example.a"], r.Left);
        Assert.Empty(_uninstalled);

        _apps["org.example.b"] = (1, Signer);
        await Install(s, packages[0]);
        Assert.Equal(["org.example.a"], s.AppsToRemove("p")!.Select(a => a.Package));
    }

    [Fact]
    public async Task AnInstallCutOff_ThenEndedWithANewerPackage_ForgetsNoApp()
    {
        Publish(1, Package("p", ["org.example.a", "org.example.b"]));
        var (s, packages) = await LoadedAsync();
        _userSays = app => app == "org.example.a" ? true : throw new InvalidOperationException("the manager ends here");
        await Assert.ThrowsAsync<InvalidOperationException>(() => Install(s, packages[0]));
        Publish(2, Package("p", ["org.example.c", "org.example.b"], "1.1.0"));
        (s, packages) = await LoadedAsync();
        _userSays = _ => true;
        Assert.Equal(ComponentFailure.None, (await Install(s, packages[0])).Failure);
        await s.RemoveAsync("p");
        Assert.Empty(_apps);
    }

    [Fact]
    public async Task Undo_KeepsDataTheUserHadKept()
    {
        _keptData.Add("org.example.a");
        Publish(1, Package("p", ["org.example.a", "org.example.b", "org.example.c"]));
        var (s, packages) = await LoadedAsync();
        _userSays = app => app != "org.example.c";
        Assert.Equal(ComponentFailure.NotInstalled, (await Install(s, packages[0])).Failure);
        Assert.Equal(["org.example.b", "org.example.a"], _uninstalled);
        Assert.Equal(["org.example.a"], _dataKept);
    }

    [Fact]
    public async Task AnAppWithVersionCodeZero_IsStillTheUsers()
    {
        _apps["org.example.a"] = (0, Signer);
        Publish(1, Package("p", ["org.example.a", "org.example.b"]));
        var (s, packages) = await LoadedAsync();
        _userSays = app => app != "org.example.b";
        Assert.Equal(ComponentFailure.NotInstalled, (await Install(s, packages[0])).Failure);
        Assert.Empty(_uninstalled);
        Assert.Single(_apps);
    }

    [Fact]
    public async Task WhenSysdsAnswerIsLost_TheAppStaysRecorded()
    {
        Publish(1, Package("p", ["org.example.a"]));
        var (s, packages) = await LoadedAsync();
        _breaksWait = true;
        Assert.Equal(ComponentFailure.HalfInstalled, (await Install(s, packages[0])).Failure);

        // sysd ends it on its own, later.
        _apps["org.example.a"] = (1, Signer);
        Assert.Equal(["org.example.a"], Start().AppsToRemove("p")!.Select(a => a.Package));
    }

    [Fact]
    public async Task WhileThePageAsksOrLoads_NothingElseStarts()
    {
        Publish(1, Package("p", ["org.example.a"]), Package("q", ["org.example.b"]));
        var page = Page(Start());
        await page.LoadAsync();
        await page.InstallAsync(page.Items[0]);
        var answer = new TaskCompletionSource<bool>();
        var remove = page.RemoveAsync(page.Items[0], text => answer.Task);
        Assert.All(page.Items, i => Assert.False(i.IsEnabled));
        await page.InstallAsync(page.Items[1]);
        answer.SetResult(false);
        await remove;
        Assert.Equal(["org.example.a"], _apps.Keys);
        Assert.All(page.Items, i => Assert.True(i.IsEnabled));

        var load = page.LoadAsync();
        await page.InstallAsync(page.Items[1]);
        await load;
        Assert.Single(_apps);
    }

    [Fact]
    public async Task ADialogThatFails_DoesNotLockThePage()
    {
        Publish(1, Package("p", ["org.example.a"]));
        var page = Page(Start());
        await page.LoadAsync();
        _userSays = _ => throw new InvalidOperationException("no dialog");
        await Assert.ThrowsAsync<InvalidOperationException>(() => page.InstallAsync(page.Items[0]));
        _userSays = _ => true;
        await page.LoadAsync();
        await page.InstallAsync(page.Items[0]);
        Assert.Equal(ComponentStatus.Installed, page.Items[0].Status);
    }

    // --- updates and removal ---

    [Fact]
    public async Task AnUpdate_KeepsWhatTheComponentBrought()
    {
        Publish(1, Package("p", ["org.example.a", "org.example.old"]));
        var (s, packages) = await LoadedAsync();
        await Install(s, packages[0]);
        Publish(2, Package("p", ["org.example.a", "org.example.b"], "1.1.0", 2));
        var page = Page(s = Start());
        await page.LoadAsync();
        Assert.Equal((ComponentStatus.UpdateAvailable, "ComponentsUpdate"), (page.Items[0].Status, page.Items[0].ActionText));

        // A refused update takes away only what it added.
        _userSays = app => app != "org.example.b";
        await page.InstallAsync(page.Items[0]);
        Assert.Equal("ComponentsFailNotInstalled", page.Notice!.Message);
        Assert.Equal(["org.example.a", "org.example.old"], _apps.Keys.Order());
        Assert.Equal("1.0.0", Assert.Single(s.State.Installed).Version);

        _userSays = _ => true;
        await page.InstallAsync(page.Items[0]);
        Assert.Equal(ComponentStatus.Installed, page.Items[0].Status);
        Assert.Equal(["org.example.a", "org.example.b", "org.example.old"], s.AppsToRemove("p")!.Select(a => a.Package).Order());
        await page.RemoveAsync(page.Items[0], _ => Task.FromResult(true));
        Assert.Empty(_apps);
    }

    [Fact]
    public async Task ANewerInstalledApp_OfTheSameMaker_IsLeftAsItIs()
    {
        _apps["org.example.a"] = (9, Signer);
        Publish(1, Package("p", ["org.example.a"]));
        var (s, packages) = await LoadedAsync();
        Assert.Equal(ComponentFailure.None, (await Install(s, packages[0])).Failure);
        Assert.Empty(_dialogs);
        Assert.Equal(9ul, _apps["org.example.a"].Version);

        // It was the user's before, and stays when the component goes.
        await s.RemoveAsync("p");
        Assert.Single(_apps);
        Assert.Empty(s.State.Installed);
    }

    [Fact]
    public async Task ANewerInstalledApp_OfAnotherMaker_IsNotTakenForIt()
    {
        _apps["org.example.a"] = (9, new string('b', 64));
        Publish(1, Package("p", ["org.example.a"]));
        var (s, packages) = await LoadedAsync();
        _userSays = _ => false; // sysd refuses such an install
        Assert.Equal(ComponentFailure.NotInstalled, (await Install(s, packages[0])).Failure);
        Assert.Single(_dialogs);
        Assert.Single(_apps);
    }

    [Fact]
    public async Task AnAppOfTwoComponents_GoesWithTheLastOne()
    {
        Publish(1, Package("p", ["org.example.shared", "org.example.a"]), Package("q", ["org.example.shared"]));
        var (s, packages) = await LoadedAsync();
        await Install(s, packages[0]);
        await Install(s, packages[1]);
        Assert.Equal(["org.example.a"], s.AppsToRemove("p")!.Select(a => a.Package));
        await s.RemoveAsync("p");
        Assert.Equal(["org.example.shared"], _apps.Keys);
        await s.RemoveAsync("q");
        Assert.Empty(_apps);
    }

    [Fact]
    public async Task AnAppRemovedInTheLibrary_IsNoticed_AndCanBePutBack()
    {
        Publish(1, Package("p", ["org.example.a", "org.example.b"]));
        var (s, packages) = await LoadedAsync();
        await Install(s, packages[0]);
        _apps.Remove("org.example.b");
        var page = Page(Start());
        await page.LoadAsync();
        Assert.Equal((ComponentStatus.AppsMissing, "ComponentsInstall"), (page.Items[0].Status, page.Items[0].ActionText));
        await page.InstallAsync(page.Items[0]);
        Assert.Equal(ComponentStatus.Installed, page.Items[0].Status);
        Assert.Equal(2, _apps.Count);
    }

    // --- the state and the service ---

    [Fact]
    public void AStateThatCannotBeRead_IsNotTakenForEmpty()
    {
        Start();
        var path = Path.Combine(_dir, "components", "state.json");
        File.WriteAllText(path, "{ broken");
        _folder!.Dispose();
        using var folder = new ComponentFolder(Path.Combine(_dir, "components"));
        var s = new ComponentService(new ComponentOptions(ComponentSource.Product, folder, "0.1.0"), new UpdateHttp(_http), _sysd.Client(), Dialog);
        Assert.Equal(ComponentFailure.StateUnreadable, s.Open());
        Assert.Equal("{ broken", File.ReadAllText(path));
    }

    [Fact]
    public void ASecondManager_GetsNoFolder()
    {
        Start();
        using var folder = new ComponentFolder(Path.Combine(_dir, "components"));
        Assert.False(folder.TryOpen());
    }

    [Fact]
    public async Task WithoutSysd_NothingCanBeInstalled()
    {
        Publish(1, Package("p", ["org.example.a"]));
        var s = Start();
        var page = new ComponentsViewModel(s, new ServiceConnection(new SysdClient("andruna-test-none", TimeSpan.FromMilliseconds(200)), new FakeHost(false)), Strings, "en-US", true);
        await page.LoadAsync();
        Assert.Equal("ServiceNotInstalledTitle", page.Notice!.Title);
        Assert.Equal((string.Empty, false), (Assert.Single(page.Items).ActionText, page.Items[0].ShowsRemove));
    }

    // --- the maintainer's tool ---

    /// <summary>What installer/components/build_components.py makes from a real APK, signed, is what the manager reads and unpacks.</summary>
    [Fact]
    public async Task ThePackagingTool_MakesWhatTheManagerTakes()
    {
        var root = RepositoryRoot();
        var source = Directory.CreateDirectory(Path.Combine(_dir, "sources", "fixture")).FullName;
        File.Copy(Path.Combine(root, "crates", "andruna-pkg", "tests", "fixtures", "real", "fixture.apk"), Path.Combine(source, "fixture.apk"));
        File.WriteAllText(Path.Combine(source, "LICENSE.txt"), "the licence");
        File.WriteAllText(Path.Combine(source, "component.json"), JsonSerializer.Serialize(new
        {
            version = "1.0.0",
            min_andruna = "0.1.0-alpha.6",
            name = new { en = "Fixture", he = "\u05d1\u05d3\u05d9\u05e7\u05d4" },
            description = new { en = "A test app.", he = "\u05d0\u05e4\u05dc\u05d9\u05e7\u05e6\u05d9\u05d4 \u05dc\u05d1\u05d3\u05d9\u05e7\u05d4." },
            licences = new[] { new { id = "MIT", url = "https://example.org/licence" } },
            source = "https://example.org/source",
            install = new[] { new[] { "fixture.apk" } },
        }));
        var output = Path.Combine(_dir, "output");
        StandInInstallers.Run("python", Path.Combine(root, "installer", "components", "build_components.py"), "build", Path.Combine(_dir, "sources"), output);

        _server.Put("/c/catalogue.json.p7", _signer.Sign(File.ReadAllBytes(Path.Combine(output, "catalogue.json"))));
        var (_, packages) = await LoadedAsync();
        var p = Assert.Single(packages);
        Assert.Equal(("fixture", "org.andruna.fixture", Signer), (p.Id, p.Steps[0].Package, p.Steps[0].Signer));
        var files = Path.Combine(_dir, "unpacked");
        Assert.Equal((ComponentFailure.None, null), ComponentUnpacker.Unpack(Path.Combine(output, p.File), p, files, default));
        Assert.Equal(File.ReadAllBytes(Path.Combine(source, "fixture.apk")), File.ReadAllBytes(Path.Combine(files, "fixture.apk")));
    }

    private static string RepositoryRoot([CallerFilePath] string here = "") => Path.GetFullPath(Path.Combine(Path.GetDirectoryName(here)!, "..", "..", ".."));
}
