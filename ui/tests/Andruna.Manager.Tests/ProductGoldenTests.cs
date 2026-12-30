using System.Runtime.CompilerServices;
using Andruna.Manager.Core.Sysd;

namespace Andruna.Manager.Tests;

/// <summary>
/// The manager's codec for the package manager messages (golden file
/// <c>v1-pkg.txt</c>) and the event and diagnostics messages
/// (<c>v1-events.txt</c>), those about links (<c>v1-links.txt</c>), permissions
/// (<c>v1-permissions.txt</c>), running apps (<c>v1-running.txt</c>) and an app's
/// proxy and adapter (<c>v1-network.txt</c>), written by
/// the Rust encoder in crates/andruna-ipc.
/// </summary>
public class ProductGoldenTests
{
    private static string Fixture(string name, [CallerFilePath] string here = "") => Path.GetFullPath(Path.Combine(
        Path.GetDirectoryName(here)!, "..", "..", "..", "crates", "andruna-ipc", "tests", "golden", name));

    private static readonly Dictionary<string, (uint Id, byte[] Payload)> Golden = new[] { "v1-pkg.txt", "v1-events.txt", "v1-links.txt", "v1-permissions.txt", "v1-running.txt", "v1-network.txt" }
        .SelectMany(f => File.ReadAllLines(Fixture(f)))
        .Where(l => l.Length > 0 && !l.StartsWith('#'))
        .Select(l => l.Split(' '))
        // The launcher's part, which the manager does not speak.
        .Where(f => f[0] is not ("request.open_link" or "response.link_opened" or "response.link_choice"))
        .ToDictionary(f => f[0], f => (uint.Parse(f[1]), Convert.FromHexString(f[2])));

    public static TheoryData<string, SysdRequest> Requests => new()
    {
        { "request.inspect_package", SysdRequest.InspectPackage([@"C:\Users\u\Downloads\base.apk", @"C:\Users\u\Downloads\split_config.he.apk"], "he-IL") },
        { "request.install_package", SysdRequest.InstallPackage([@"C:\x\app.apk"]) },
        { "request.uninstall_package", SysdRequest.UninstallPackage("com.example.app", true) },
        { "request.list_package_info", SysdRequest.ListPackageInfo("en-US") },
        { "request.start_activity", SysdRequest.StartActivity("com.example.app", "com.example.app.Second") },
        { "request.clear_package_data", SysdRequest.ClearPackageData("com.example.app", false) },
        { "request.clear_package_cache", SysdRequest.ClearPackageData("com.example.app", true) },
        { "request.begin_install", SysdRequest.BeginInstall([@"C:\x\app.apk", @"C:\x\split.apk"]) },
        { "request.begin_install_deleting_data", SysdRequest.BeginInstallDeletingData([@"C:\x\app.apk"], 9) },
        { "request.wait_install", SysdRequest.WaitInstall(0x0102030405060708, 7, 500) },
        { "request.cancel_install", SysdRequest.CancelInstall(0x0102030405060708) },
        { "request.get_installer_source", SysdRequest.GetInstallerSource("com.example.app") },
        { "request.set_installer_source", SysdRequest.SetInstallerSource("com.example.app", InstallerChoice.On) },
        { "request.get_desktop_shortcut", SysdRequest.GetDesktopShortcut("com.example.app") },
        { "request.set_desktop_shortcut", SysdRequest.SetDesktopShortcut("com.example.app", true) },
        { "request.get_app_links", SysdRequest.GetAppLinks("com.example.app") },
        { "request.get_site_links", SysdRequest.GetSiteLinks("com.example.app") },
        { "request.set_site_links", SysdRequest.SetSiteLinks("com.example.app", false) },
        { "request.check_site_links", SysdRequest.CheckSiteLinks("com.example.app") },
        { "request.get_app_network", SysdRequest.GetAppNetwork("com.example.app") },
        { "request.set_app_proxy", SysdRequest.SetAppProxy("com.example.app", new(ProxyMode.Own, "proxy.example", 3128, "me", "s3cret")) },
        { "request.set_app_proxy_keep", SysdRequest.SetAppProxy("com.example.app", new(ProxyMode.Own, "proxy.example", 3128, "me", null)) },
        { "request.set_app_proxy_socks5", SysdRequest.SetAppProxy("com.example.app", new(ProxyMode.Own, "proxy.example", 3128, "me", "s3cret", ProxyKind.Socks5, true)) },
        { "request.set_app_adapter", SysdRequest.SetAppAdapter("com.example.app", "{A1}", true) },
        { "request.set_app_links", SysdRequest.SetAppLinks("com.example.app", LinkChoice.On) },
        { "request.list_running_apps", SysdRequest.ListRunningApps() },
        { "request.stop_app", SysdRequest.StopApp("com.example.app") },
        { "request.get_permissions", SysdRequest.GetPermissions("com.example.app") },
        { "request.set_permission", SysdRequest.SetPermission("com.example.app", "android.permission.SYSTEM_ALERT_WINDOW", true) },
        { "request.wait_events", SysdRequest.WaitEvents(0x0102030405060708, 41, 25_000) },
        { "request.wait_events_now", SysdRequest.WaitEvents(0, ulong.MaxValue, 0) },
        { "request.get_missing_functions", SysdRequest.GetMissingFunctions("com.example.app") },
        { "request.report_missing_functions", SysdRequest.ReportMissingFunctions([new("lx:epoll_pwait2", 7), new("service:package.getInstalledModules", 1)]) },
    };

    public static TheoryData<string, SysdResponse> Responses => new()
    {
        {
            "response.package_details", new SysdResponse.Details(new PackageDetails(
                "com.example.app", 0x1_0000_0007, "1.0", "דוגמה", 21, 34, string.Concat(Enumerable.Repeat("ab", 32)), 3,
                ["android.permission.INTERNET"], ["arm64-v8a", "x86_64"], "x86_64", 0, @"C:\a\icon.png",
                ["com.example.app", "fb123"], 9, "1.9"))
        },
        { "response.installed", new SysdResponse.Installed(new InstallOutcome("com.example.app", 7, "1.0", false, CompileStatus.Unavailable, "andruna-app.exe not found", 1)) },
        { "response.uninstalled", new SysdResponse.Uninstalled() },
        { "response.data_cleared", new SysdResponse.DataCleared(5_000_000_123) },
        { "response.install_begun", new SysdResponse.InstallBegun(0x0102030405060708) },
        { "response.install_progress", new SysdResponse.Progress(new InstallProgress(7, InstallProgressStage.ExtractingLibraries, 3_000_000_000, 5_000_000_123, true)) },
        { "response.install_progress_compiling", new SysdResponse.Progress(new InstallProgress(9, InstallProgressStage.Compiling, 0, 0, true)) },
        { "response.install_cancel_noted", new SysdResponse.InstallCancelNoted(true) },
        { "response.installer_source", new SysdResponse.InstallerSource(new InstallerSourceInfo(InstallerChoice.On, false, 4012, string.Concat(Enumerable.Repeat("ab", 32)))) },
        { "response.desktop_shortcut", new SysdResponse.DesktopShortcut(new DesktopShortcutInfo(true, false)) },
        {
            "response.app_network", new SysdResponse.AppNetwork(new AppNetworkInfo(
                ProxyMode.Own, "proxy.example", 3128, "me", true, "{A1}", "Work VPN", true, false, [new("{B2}", "Wi-Fi")]))
        },
        {
            "response.app_network_socks5", new SysdResponse.AppNetwork(new AppNetworkInfo(
                ProxyMode.Own, "proxy.example", 3128, "me", true, "{A1}", "Work VPN", true, false, [new("{B2}", "Wi-Fi")], ProxyKind.Socks5, true))
        },
        {
            "response.app_network_unreadable", new SysdResponse.AppNetwork(new AppNetworkInfo(
                ProxyMode.Unreadable, "proxy.example", 3128, "me", true, "{A1}", "Work VPN", true, false, []))
        },
        {
            "response.site_links", new SysdResponse.SiteLinks(new SiteLinksInfo(true, true, [
                new("example.com", SiteState.Verified), new("*.example.org", SiteState.Refused),
                new("example.net", SiteState.Unread), new("new.example", SiteState.Unchecked)]))
        },
        {
            "response.app_links", new SysdResponse.AppLinks(new AppLinksInfo(LinkChoice.On, [
                new("com.example.app", LinkState.Registered), new("example", LinkState.Taken), new("fb123", LinkState.Off)]))
        },
        {
            "response.running_apps", new SysdResponse.RunningApps([
                new("com.example.app", RunState.Window), new("com.example.music", RunState.Background), new("com.example.kept", RunState.Cached)])
        },
        {
            "response.permissions", new SysdResponse.Permissions([
                new("android.permission-group.CAMERA", PermissionState.Once), new("android.permission-group.LOCATION", PermissionState.Off),
                new("android.permission-group.CONTACTS", PermissionState.OnButOffInWindows),
                new("android.permission.SYSTEM_ALERT_WINDOW", PermissionState.On)])
        },
        { "response.error_cancelled", new SysdResponse.Error(SysdErrorCode.Cancelled, "the install was cancelled (cancelled)") },
        {
            "response.package_infos", new SysdResponse.PackageInfos([new PackageInfo(
                "com.example.app", "Example", 7, "1.0", @"C:\a\icon.ico", @"C:\a\icon.png", ["com.example.app.Main"],
                1_795_000_000_000, 123_456, "Andruna.com.example.app")])
        },
        { "response.error_invalid_signature", new SysdResponse.Error(SysdErrorCode.InvalidSignature, "APK Signature Scheme v2 digest of chunked contents does not match") },
        { "response.events_empty", new SysdResponse.Events(new SysdEventBatch(0x0102030405060708, 41, false, [])) },
        {
            "response.events", new SysdResponse.Events(new SysdEventBatch(0x0102030405060708, 44, true, [
                new SysdEvent.NotificationPosted(42, 1_795_000_000_000, "com.example.chat", 3, string.Empty, "messages", "דנה", "Hello",
                    4, "com.example.chat.MainActivity", new PngImage([0x89, (byte)'P', (byte)'N', (byte)'G', 0x0d, 0x0a, 0x1a, 0x0a]),
                    "dana@example.com", new PictureImage([0xFF, 0xD8, 0xFF, 0xE0]), new NotificationProgress(0.425), AlertOnce: true)
                {
                    Actions = new(new NotificationAction(0, 0xFFFF0001, "Reply", "Message דנה"), new NotificationAction(2, 7, "Mark read")),
                },
                new SysdEvent.NotificationRemoved(43, 1_795_000_000_500, "com.example.chat", -1, "t"),
                new SysdEvent.AppCrashed(44, 1_795_000_001_000, "com.example.app", 4242, 0xC0000005, "java.lang.IllegalStateException: boom"),
            ]))
        },
        { "response.missing_functions", new SysdResponse.MissingFunctions(new MissingFunctionReport(1_795_000_000_000, [new("lx:epoll_pwait2", 7)])) },
        { "response.reported", new SysdResponse.Reported() },
        { "response.error_not_permitted", new SysdResponse.Error(SysdErrorCode.NotPermitted, "not a host") },
    };

    [Fact]
    public void Fixtures_CoverEveryMessage()
    {
        var names = Requests.Select(r => (string)r[0]).Concat(Responses.Select(r => (string)r[0]));
        Assert.Equal(Golden.Keys.Order(), names.Order());
    }

    [Theory]
    [MemberData(nameof(Requests))]
    public void Requests_EncodeToTheGoldenBytes(string name, SysdRequest request)
    {
        var (id, payload) = Golden[name];

        Assert.Equal(Convert.ToHexString(payload), Convert.ToHexString(SysdWire.EncodeRequest(request, id)));

        // The test server reads what the client writes.
        var (gotId, decoded) = TestWire.DecodeRequest(payload);
        Assert.Equal(id, gotId);
        Assert.Equal(Convert.ToHexString(payload), Convert.ToHexString(SysdWire.EncodeRequest(decoded, id)));
    }

    [Theory]
    [MemberData(nameof(Responses))]
    public void Responses_DecodeFromTheGoldenBytes(string name, SysdResponse expected)
    {
        var (id, payload) = Golden[name];

        var (gotId, response) = SysdWire.DecodeResponse(payload);

        Assert.Equal(id, gotId);
        Assert.Equal(expected, response);
        Assert.Equal(Convert.ToHexString(payload), Convert.ToHexString(TestWire.Encode(expected, id)));
    }

    [Fact]
    public void Decoder_RejectsEveryTruncation_AndHugeCounts()
    {
        foreach (var (name, (_, payload)) in Golden.Where(g => g.Key.StartsWith("response.", StringComparison.Ordinal)))
        {
            for (var cut = 0; cut < payload.Length; cut++)
            {
                if (name.StartsWith("response.app_network", StringComparison.Ordinal) && cut == payload.Length - 2)
                {
                    // As an older sysd sends it: an HTTP proxy, and not for all connections.
                    var old = Assert.IsType<SysdResponse.AppNetwork>(SysdWire.DecodeResponse(payload.AsSpan(0, cut)).Response);
                    Assert.Equal((ProxyKind.Http, false), (old.Value.Kind, old.Value.All));
                    continue;
                }

                Assert.Throws<SysdProtocolException>(() => SysdWire.DecodeResponse(payload.AsSpan(0, cut)));
            }

            Assert.Throws<SysdProtocolException>(() => SysdWire.DecodeResponse([.. payload, 0]));
        }

        foreach (var counted in new[] { "response.package_infos", "response.missing_functions" })
        {
            var huge = Golden[counted].Payload.ToArray();
            var at = counted == "response.package_infos" ? SysdWire.HeaderLength : SysdWire.HeaderLength + 8;
            huge.AsSpan(at, 4).Fill(0xFF);
            Assert.Throws<SysdProtocolException>(() => SysdWire.DecodeResponse(huge));
        }
    }

    [Fact]
    public void UnknownEventTypes_AreSkipped()
    {
        var batch = new SysdEventBatch(1, 2, false, [new SysdEvent.Unknown(1, 5, 99), new SysdEvent.NotificationRemoved(2, 6, "a.b", 1, string.Empty)]);
        var bytes = TestWire.Encode(new SysdResponse.Events(batch), 3);

        var (_, decoded) = SysdWire.DecodeResponse(bytes);

        Assert.Equal(new SysdResponse.Events(batch), decoded);
    }
}
