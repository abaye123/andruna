using System.Buffers.Binary;
using System.Diagnostics;
using System.IO.Compression;
using System.Runtime.CompilerServices;
using System.Text.Json;
using Andruna.Manager.Core.Dialogs;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Tests;

/// <summary>
/// Not a test of behavior: with ANDRUNA_SCREENSHOTS set to a folder, renders
/// every page of a Debug build of the manager in Hebrew and English, light
/// and dark, against this test's fake sysd with demo apps, into that folder
/// (ANDRUNA_MANAGER_SNAPSHOT, see ui/README.md). Without the variable it
/// does nothing. The demo data exists only here.
/// </summary>
public class Screenshots
{
    private const string Instance = "screenshots";

    internal static string ManagerExe([CallerFilePath] string here = "") => Path.GetFullPath(Path.Combine(
        Path.GetDirectoryName(here)!, "..", "..", "src", "Andruna.Manager", "bin", "x64", "Debug", "net10.0-windows10.0.26100.0", "win-x64", "Andruna.Manager.exe"));

    [Fact]
    public async Task RenderAllPages()
    {
        var output = Environment.GetEnvironmentVariable("ANDRUNA_SCREENSHOTS");
        if (string.IsNullOrEmpty(output))
        {
            return;
        }

        Directory.CreateDirectory(output);
        var work = Path.Combine(Path.GetTempPath(), "andruna-screenshots-" + Guid.NewGuid().ToString("N"));
        var root = Path.Combine(work, "root");
        var icons = Path.Combine(work, "icons");
        Directory.CreateDirectory(icons);
        Directory.CreateDirectory(Path.Combine(root, "logs"));
        File.WriteAllLines(Path.Combine(root, "logs", "sysd.log"), [
            "ts=2026-11-27T14:02:11.204Z level=info event=starting version=0.1.0 instance=default",
            "ts=2026-11-27T14:02:11.219Z level=info event=ready pipe=\\\\.\\pipe\\Andruna.sysd.S-1-5-21.1.default",
            "ts=2026-11-27T14:02:15.880Z level=info event=host_started package=com.example.notes pid=8812",
            "ts=2026-11-27T14:09:42.031Z level=info event=host_exited package=com.example.notes pid=8812 code=-1073741819",
        ]);
        var apps = new[]
        {
            Demo("com.example.notes", "Notes", "פתקים", 0x2E7D32, 18_400_000),
            Demo("org.example.maps", "City Maps", "מפות העיר", 0x1565C0, 64_200_000),
            Demo("com.example.chat", "Chat", "צ'אט", 0x6A1B9A, 41_900_000),
            Demo("org.example.weather", "Weather", "מזג אוויר", 0xEF6C00, 9_700_000),
            Demo("com.example.bank", "Bank", "הבנק", 0x00838F, 77_300_000),
            // An input method: no launcher activity, so its Open button is disabled.
            Demo("com.example.keyboard", "Keyboard", "מקלדת", 0x546E7A, 3_100_000),
        };
        var apk = Path.Combine(work, "transit.apk");
        File.WriteAllBytes(apk, [0x50, 0x4B, 5, 6, .. new byte[18]]);
        var transitIcon = WriteIcon(Path.Combine(icons, "transit.png"), 0xC62828);

        // Google's own services, which cannot work as an app.
        var googleApk = Path.Combine(work, "play-services.apk");
        File.WriteAllBytes(googleApk, [0x50, 0x4B, 5, 6, .. new byte[18]]);

        // An app that asks for 40 permissions: only the list in the install dialog scrolls.
        var bigApk = Path.Combine(work, "travel.apk");
        // An older version than the data the user kept (ADR 0292).
        var olderApk = Path.Combine(work, "older.apk");
        File.WriteAllBytes(olderApk, [0x50, 0x4B, 5, 6, .. new byte[18]]);
        File.WriteAllBytes(bigApk, [0x50, 0x4B, 5, 6, .. new byte[18]]);
        var travelIcon = WriteIcon(Path.Combine(icons, "travel.png"), 0x283593);
        var manyPermissions = Permissions.Known.Keys.Select(k => "android.permission." + k)
            .Concat(new[] { "ACCESS_WIFI_STATE", "CHANGE_WIFI_STATE", "NFC", "USE_BIOMETRIC", "SCHEDULE_EXACT_ALARM", "REQUEST_INSTALL_PACKAGES",
                "BLUETOOTH_SCAN", "NEARBY_WIFI_DEVICES", "READ_CALENDAR", "WRITE_CALENDAR", "BODY_SENSORS", "ACTIVITY_RECOGNITION",
                "USE_FULL_SCREEN_INTENT", "SYSTEM_ALERT_WINDOW", "READ_SYNC_SETTINGS", "WRITE_SYNC_SETTINGS", "GET_ACCOUNTS" }
                .Select(k => "android.permission." + k))
            .Concat(new[] { "org.example.travel.permission.C2D_MESSAGE", "com.google.android.c2dm.permission.RECEIVE", "org.example.travel.permission.MAPS_RECEIVE",
                "com.android.vending.BILLING", "org.example.travel.DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION" })
            .ToList();

        // The status sysd gives, by time: About must follow it while it is shown.
        var statusFlipAt = long.MaxValue;
        var statusFaultedFirst = false;
        byte[] Status(uint id)
        {
            var faulted = (DateTime.UtcNow.Ticks >= Volatile.Read(ref statusFlipAt)) != Volatile.Read(ref statusFaultedFirst);
            return faulted
                ? TestWire.Encode(new SysdResponse.Error(SysdErrorCode.Internal, "status unavailable"), id)
                : TestWire.Encode(new SysdResponse.StatusReply(new SysdStatus(4120, 3_725_000, 1, 2, 30_000, "0.1.0")), id);
        }

        PackageInfo Info((string Package, string En, string He, uint Color, ulong Size) a, string locale) => new(
            a.Package, locale.StartsWith("he", StringComparison.Ordinal) ? a.He : a.En, 30, "3.2.1", string.Empty,
            WriteIcon(Path.Combine(icons, a.Package + ".png"), a.Color), a.Package == "com.example.keyboard" ? [] : [a.Package + ".MainActivity"], 1_795_000_000_000, a.Size, "Andruna.App." + a.Package);

        var crashSent = 1;

        // The Google account (ADR 0181): none at first; signed in for the google-signed-in images.
        using var google = new FakeGoogleAccount();

        // The system dialog the next WaitDialog hands out (sysd's dialog queue), once.
        DialogBody? nextDialog = null;
        byte[] Dialog(uint id, SysdRequest req)
        {
            var body = Interlocked.Exchange(ref nextDialog, null);
            if (body is null)
            {
                return Delay(() => TestWire.Encode(new SysdResponse.Dialogs(new DialogBatch([], null)), id));
            }

            var he = req.Locale?.StartsWith("he", StringComparison.Ordinal) == true;
            var dialog = body is DialogBody.Crash
                ? new SysdDialog(7, "com.example.notes", he ? "פתקים" : "Notes", string.Empty, body)
                : new SysdDialog(8, "org.example.maps", he ? "מפות העיר" : "City Maps", WriteIcon(Path.Combine(icons, "org.example.maps.png"), 0x1565C0), body);
            return TestWire.Encode(new SysdResponse.Dialogs(new DialogBatch([], dialog)), id);
        }

        PasswordOwner Owner(ulong id, int app, string locale, PasswordApp state = PasswordApp.Installed) => new(
            id, apps[app].Package, locale.StartsWith("he", StringComparison.Ordinal) ? apps[app].He : apps[app].En,
            state == PasswordApp.Installed ? WriteIcon(Path.Combine(icons, apps[app].Package + ".png"), apps[app].Color) : string.Empty, state);

        AccountApp Viewer(int app, string locale) => new(
            apps[app].Package, locale.StartsWith("he", StringComparison.Ordinal) ? apps[app].He : apps[app].En,
            WriteIcon(Path.Combine(icons, apps[app].Package + ".png"), apps[app].Color));

        byte[]? Handle(uint id, SysdRequest req) => google.Answer(id, req) ?? req.Kind switch
        {
            SysdWire.Kind.ListPasswords => TestWire.Encode(new SysdResponse.Passwords(new PasswordList(
                true, 0,
                [
                    new(Owner(1, 4, req.Locale ?? "en"), "someone@example.org", 1_795_000_000_000),
                    new(Owner(2, 4, req.Locale ?? "en"), "second-user", 1_795_000_000_000),
                    new(Owner(3, 2, req.Locale ?? "en", PasswordApp.NotInstalled), "someone", 1_795_000_000_000),
                ],
                [Owner(4, 3, req.Locale ?? "en")])), id),
            SysdWire.Kind.ListAccounts => TestWire.Encode(new SysdResponse.Accounts(
                [
                    new(new("someone@example.org", UserAccount.Google), Viewer(0, req.Locale ?? "en"), [Viewer(4, req.Locale ?? "en"), Viewer(3, req.Locale ?? "en")]),
                    new(new("dana", "com.example.notes"), Viewer(2, req.Locale ?? "en"), []),
                ]), id),
            SysdWire.Kind.WaitDialog => Dialog(id, req),
            SysdWire.Kind.DialogShown => TestWire.Encode(new SysdResponse.DialogShownNoted(), id),
            SysdWire.Kind.FinishDialog => TestWire.Encode(new SysdResponse.DialogFinished(), id),
            SysdWire.Kind.Status => Status(id),
            SysdWire.Kind.InspectPackage when req.Paths is [var p] && p == bigApk => TestWire.Encode(new SysdResponse.Details(new PackageDetails(
                "org.example.travel", 1207, "12.0.7", req.Locale?.StartsWith("he", StringComparison.Ordinal) == true ? "מסלולי טיול" : "Trip Planner", 26, 35,
                "7c1e9b04d2a65f38e0b7c9a1d4f2e6b80a3c5d7e9f1b2c4d6e8fa0b1c3d5e7f9", 3,
                manyPermissions, [], string.Empty, 0, travelIcon, ["org.example.travel", "fb1234567890"])), id),
            SysdWire.Kind.ListPackageInfo => TestWire.Encode(new SysdResponse.PackageInfos(apps.Select(a => Info(a, req.Locale ?? "en")).OrderBy(i => i.Package).ToList()), id),
            SysdWire.Kind.InspectPackage when req.Paths is [var p] && p == apk => TestWire.Encode(new SysdResponse.Details(new PackageDetails(
                "org.example.transit", 412, "5.0.3", req.Locale?.StartsWith("he", StringComparison.Ordinal) == true ? "תחבורה ציבורית" : "Transit", 26, 35,
                "3f9a1c0e5b7d2a4c6e8f0a1b2c3d4e5f60718293a4b5c6d7e8f9a0b1c2d3e4f5", 3,
                ["android.permission.INTERNET", "android.permission.ACCESS_FINE_LOCATION", "android.permission.POST_NOTIFICATIONS", "android.permission.ACCESS_NETWORK_STATE", "org.example.transit.permission.C2D_MESSAGE"],
                [], string.Empty, 0, transitIcon, ["org.example.transit"])), id),
            SysdWire.Kind.InspectPackage when req.Paths is [var p] && p == olderApk => TestWire.Encode(new SysdResponse.Details(new PackageDetails(
                "org.example.transit", 412, "5.0.3", req.Locale?.StartsWith("he", StringComparison.Ordinal) == true ? "תחבורה ציבורית" : "Transit", 26, 35,
                "3f9a1c0e5b7d2a4c6e8f0a1b2c3d4e5f60718293a4b5c6d7e8f9a0b1c2d3e4f5", 3,
                ["android.permission.INTERNET", "android.permission.ACCESS_FINE_LOCATION"], [], string.Empty, 0, transitIcon, null, 530, "5.3.0")), id),
            SysdWire.Kind.InspectPackage when req.Paths is [var p] && p == googleApk => TestWire.Encode(new SysdResponse.Details(new PackageDetails(
                "com.google.android.gms", 254_100_000, "25.41.00", "Google Play services", 26, 35,
                "f0fd6c5b410f25cb25c3b53346c8972fae30f8ee7411df910480ad6b2d60db83", 3,
                manyPermissions, [], string.Empty, 0, transitIcon)), id),
            SysdWire.Kind.InspectPackage => TestWire.Encode(new SysdResponse.Details(new PackageDetails(
                "com.example.notes", 30, "3.2.1", "Notes", 24, 35, "ab", 2,
                ["android.permission.INTERNET", "android.permission.CAMERA", "android.permission.READ_MEDIA_IMAGES", "android.permission.POST_NOTIFICATIONS", "android.permission.VIBRATE"],
                [], string.Empty, 30, string.Empty)), id),
            SysdWire.Kind.ListRunningApps => TestWire.Encode(new SysdResponse.RunningApps([new("com.example.notes", RunState.Background)]), id),
            SysdWire.Kind.GetPermissions => TestWire.Encode(new SysdResponse.Permissions([
                new("android.permission-group.CAMERA", PermissionState.On), new("android.permission.SYSTEM_ALERT_WINDOW", PermissionState.Off)]), id),
            SysdWire.Kind.GetDesktopShortcut => TestWire.Encode(new SysdResponse.DesktopShortcut(new(true, false)), id),
            SysdWire.Kind.GetAppNetwork => TestWire.Encode(new SysdResponse.AppNetwork(new AppNetworkInfo(
                ProxyMode.Own, "proxy.example.com", 3128, "me", true, "{1}", "Work VPN", false, false, [new("{2}", "Wi-Fi")], ProxyKind.Socks5, true)), id),
            SysdWire.Kind.GetSiteLinks => TestWire.Encode(new SysdResponse.SiteLinks(new SiteLinksInfo(true, false, [
                new("notes.example.com", SiteState.Verified), new("example.org", SiteState.Refused)])), id),
            SysdWire.Kind.GetAppLinks => TestWire.Encode(new SysdResponse.AppLinks(new AppLinksInfo(LinkChoice.On, [
                new("com.example.notes", LinkState.Registered), new("notes", LinkState.Taken)])), id),
            SysdWire.Kind.WaitEvents when req.After == ulong.MaxValue => TestWire.Encode(new SysdResponse.Events(new SysdEventBatch(7, 3, false, [])), id),
            SysdWire.Kind.WaitEvents when req.Epoch == 7 && req.After == 3 && Interlocked.Exchange(ref crashSent, 1) == 0 => TestWire.Encode(new SysdResponse.Events(new SysdEventBatch(7, 4, false, [
                new SysdEvent.AppCrashed(4, 1_795_000_000_000, "com.example.notes", 8812, 0xC0000005, string.Empty)])), id),
            SysdWire.Kind.WaitEvents when req.TimeoutMs == 0 => TestWire.Encode(new SysdResponse.Events(new SysdEventBatch(7, 4, false, [
                new SysdEvent.AppCrashed(2, 1_795_000_000_000, "com.example.notes", 8812, 0xC0000005, string.Empty),
                new SysdEvent.AppCrashed(4, 1_795_000_600_000, "org.example.maps", 9120, 1, "java.lang.IllegalStateException: no map tiles cache")])), id),
            SysdWire.Kind.WaitEvents => Delay(() => TestWire.Encode(new SysdResponse.Events(new SysdEventBatch(7, req.After, false, [])), id)),
            SysdWire.Kind.GetMissingFunctions => TestWire.Encode(new SysdResponse.MissingFunctions(new MissingFunctionReport(1_795_000_000_000, [
                new("lx:epoll_pwait2", 1834), new("service:package.getInstalledModules", 412), new("lx:io_uring_setup", 97), new("service:window.getDisplayCutout", 12)])), id),
            _ => FakeSysd.Answer(id, req, apps.Select(a => a.Package).ToList()),
        };

        await using var sysd = new FakeSysd(Handle, SysdEndpoint.PipeNameForCurrentUser(Instance));
        foreach (var language in new[] { "english", "hebrew" })
        {
            foreach (var theme in new[] { "light", "dark" })
            {
                var suffix = $"{(language == "hebrew" ? "he" : "en")}-{theme}";
                var settings = Path.Combine(work, $"settings-{suffix}.json");
                File.WriteAllText(settings, $"{{ \"language\": \"{language}\", \"theme\": \"{theme}\" }}");
                foreach (var (name, args) in new (string, string[])[]
                         {
                             ("library", ["--page", "library"]),
                             ("google", ["--page", "google"]),
                             ("passwords", ["--page", "passwords"]),
                             ("app", ["--app", "com.example.notes"]),
                             ("install", ["--install", apk]),
                             ("install-many", ["--install", bigApk]),
                             ("install-older", ["--install", olderApk]),
                             ("install-google", ["--install", googleApk]),
                             ("diagnostics", ["--diagnostics", "com.example.notes"]),
                             ("settings", ["--page", "settings"]),
                             ("special-access", ["--page", "special-access"]),
                             ("accounts-page", ["--page", "accounts"]),
                             ("get-apps", ["--page", "get-apps"]),
                             ("components", ["--page", "components"]),
                             ("notices", ["--page", "notices"]),
                         })
                {
                    Run(args, settings, root, "ANDRUNA_MANAGER_SNAPSHOT", Path.Combine(output, $"{name}-{suffix}.png"));
                }

                // The Google page with an account signed in: microG, the address, the link to its settings.
                google.FinishSignIn("someone@example.org");
                Run(["--page", "google"], settings, root, "ANDRUNA_MANAGER_SNAPSHOT", Path.Combine(output, $"google-signed-in-{suffix}.png"));
                Run(["--page", "google"], settings, root, "ANDRUNA_MANAGER_SNAPSHOT", Path.Combine(output, $"narrow-google-signed-in-{suffix}.png"),
                    new Dictionary<string, string> { ["ANDRUNA_MANAGER_DEBUG_WIDTH"] = "640" });
                google.Change(s => s with { Tier = GoogleTier.None, Outcome = GoogleSignInOutcome.None, Email = string.Empty });

                // The library as a list (the view choice is kept in the settings file).
                var listSettings = Path.Combine(work, $"settings-list-{suffix}.json");
                File.WriteAllText(listSettings, $"{{ \"language\": \"{language}\", \"theme\": \"{theme}\", \"library_view\": \"list\" }}");
                Run(["--page", "library"], listSettings, root, "ANDRUNA_MANAGER_SNAPSHOT", Path.Combine(output, $"library-list-{suffix}.png"));

                // About while sysd changes: running, then failing 2.5 s after start; and the reverse.
                foreach (var (name, faultedFirst) in new[] { ("settings-live-faulted", false), ("settings-live-recovered", true) })
                {
                    Volatile.Write(ref statusFaultedFirst, faultedFirst);
                    Volatile.Write(ref statusFlipAt, DateTime.UtcNow.AddSeconds(2.5).Ticks);
                    Run(["--page", "settings"], settings, root, "ANDRUNA_MANAGER_SNAPSHOT", Path.Combine(output, $"{name}-{suffix}.png"));
                    Volatile.Write(ref statusFlipAt, long.MaxValue);
                    Volatile.Write(ref statusFaultedFirst, false);
                }

                // The report page (ADR 0261), against a report worker that is configured but never
                // contacted: empty, from an app's window with its picture, and the parts of it.
                var capture = new string('c', 32);
                var folder = Path.Combine(root, "diagnostics", "report-capture");
                foreach (var (name, show, args, width, height) in new (string, string, string[], int, int)[]
                         {
                             ("report-empty", string.Empty, ["--page", "report"], 1080, 720),
                             ("report-window", string.Empty, ["--report", "com.example.notes", "--capture", capture], 1080, 1200),
                             ("report-preview", "preview", ["--report", "com.example.notes", "--capture", capture], 1080, 900),
                             ("report-hide", "hide", ["--report", "com.example.notes", "--capture", capture], 1080, 900),
                             ("report-protected", string.Empty, ["--report", "com.example.bank", "--capture", "protected"], 1080, 1000),
                             ("report-sent", "sent-without-pictures", ["--report", "com.example.notes", "--capture", capture], 1080, 720),
                             ("report-end", "end", ["--report", "com.example.notes", "--capture", capture], 1080, 900),
                             // The folder for the user's own agent (ADR 0280).
                             ("report-agent", "agent", ["--report", "com.example.notes", "--capture", capture], 1080, 720),
                             ("report-agent-preview", "agent-preview", ["--report", "com.example.notes", "--capture", capture], 1080, 900),
                             ("report-agent-ready", "agent-ready", ["--report", "com.example.notes", "--capture", capture], 1080, 720),
                             ("report-agent-failed", "agent-failed", ["--report", "com.example.notes", "--capture", capture], 1080, 720),
                             ("report-agent-narrow", "agent-ready", ["--report", "com.example.notes", "--capture", capture], 640, 480),
                             ("report-narrow", "end", ["--report", "com.example.notes", "--capture", capture], 640, 720),
                         })
                {
                    var agents = Path.Combine(root, "diagnostics", "agent");
                    if (Directory.Exists(agents))
                    {
                        Directory.Delete(agents, recursive: true);
                    }

                    Directory.CreateDirectory(Path.GetDirectoryName(agents)!);
                    File.Delete(agents);
                    if (show == "agent-failed")
                    {
                        // A file where the folder goes.
                        File.WriteAllText(agents, string.Empty);
                    }

                    Directory.CreateDirectory(folder);
                    var file = Path.Combine(folder, capture + ".png");
                    File.Copy(WriteIcon(Path.Combine(work, "window.png"), 0x2E7D32, 420), file, overwrite: true);
                    Run(args, settings, root, "ANDRUNA_MANAGER_SNAPSHOT", Path.Combine(output, $"{name}-{suffix}.png"), new Dictionary<string, string>
                    {
                        ["ANDRUNA_REPORT_ENDPOINT"] = "https://reports.invalid/",
                        ["ANDRUNA_REPORT_KEY"] = "screenshots",
                        ["ANDRUNA_MANAGER_DEBUG_WIDTH"] = $"{width}",
                        ["ANDRUNA_MANAGER_DEBUG_HEIGHT"] = $"{height}",
                        ["ANDRUNA_MANAGER_DEBUG_REPORT_SHOW"] = show,
                        ["ANDRUNA_MANAGER_DEBUG_REPORT_TEXT"] = name == "report-empty" ? string.Empty : language == "hebrew"
                            ? "פתחתי פתק חדש, כתבתי בו, והטקסט לא נשמר."
                            : "I opened a new note and wrote in it, and the text was not saved.",
                    });
                }

                RenderReportCenter(language, suffix, settings, root, output);

                // The narrowest window: page titles keep their line, the commands wrap below them.
                foreach (var (name, args) in new (string, string[])[]
                         {
                             ("narrow-diagnostics", ["--diagnostics", "com.example.notes"]),
                             ("narrow-library", ["--page", "library"]),
                             ("narrow-app", ["--app", "com.example.notes"]),
                             ("narrow-settings", ["--page", "settings"]),
                         })
                {
                    Run(args, settings, root, "ANDRUNA_MANAGER_SNAPSHOT", Path.Combine(output, $"{name}-{suffix}.png"), new Dictionary<string, string>
                    {
                        ["ANDRUNA_MANAGER_DEBUG_WIDTH"] = "640",
                        ["ANDRUNA_REPORT_ENDPOINT"] = "https://reports.invalid/",
                        ["ANDRUNA_REPORT_KEY"] = "screenshots",
                    });
                }

                Volatile.Write(ref nextDialog, new DialogBody.Crash(8812, 0xC0000005, string.Empty));
                Run(["--background"], settings, root, "ANDRUNA_MANAGER_SNAPSHOT_CRASH", Path.Combine(output, $"crash-{suffix}.png"));

                // Runtime permission requests (P-22): a group with "only this time", and one without.
                foreach (var (name, body) in new (string, DialogBody)[]
                         {
                             ("permission-location", new DialogBody.Permission("android.permission-group.LOCATION", ["android.permission.ACCESS_FINE_LOCATION"], true)),
                             ("permission-location-manual", new DialogBody.Permission(
                                 "android.permission-group.LOCATION", ["android.permission.ACCESS_FINE_LOCATION"], true, WindowsLocation.NoPosition)),
                             // The list under a sign-in field and the question to save (ADR 0208).
                             ("sign-in-offer", new DialogBody.SignInOffer(200, 200, 360, 140, language == "hebrew", ["someone@example.org", "second-user"])),
                             ("save-password", new DialogBody.SavePassword("someone@example.org", false)),
                             // An app that installs, updates and removes apps (ADR 0211).
                             ("install-request", new DialogBody.Install(
                                 "org.example.transit", language == "hebrew" ? "תחבורה" : "Transit", transitIcon, "3.2", 32, string.Empty, 0,
                                 ["android.permission.INTERNET", "android.permission.ACCESS_FINE_LOCATION", "android.permission.POST_NOTIFICATIONS"], [])),
                             ("older-request", new DialogBody.Install(
                                 "org.example.transit", language == "hebrew" ? "תחבורה" : "Transit", transitIcon, "3.2", 32, string.Empty, 0,
                                 ["android.permission.INTERNET"], [], 40, "4.0")),
                             ("update-request", new DialogBody.Install(
                                 "org.example.transit", language == "hebrew" ? "תחבורה" : "Transit", transitIcon, "3.3", 33, "3.2", 32,
                                 ["android.permission.INTERNET", "android.permission.ACCESS_FINE_LOCATION", "android.permission.CAMERA"], ["android.permission.CAMERA"])),
                             ("install-set-request", new DialogBody.InstallSet([
                                 new("org.example.transit", language == "hebrew" ? "תחבורה" : "Transit", transitIcon, "3.3", 33, "3.2", 32,
                                     ["android.permission.INTERNET", "android.permission.CAMERA"], ["android.permission.CAMERA"]),
                                 new("org.example.maps", language == "hebrew" ? "מפות" : "Maps", string.Empty, "1.0", 1, string.Empty, 0,
                                     ["android.permission.INTERNET"], []),
                             ])),
                             ("uninstall-request", new DialogBody.Uninstall("org.example.transit", language == "hebrew" ? "תחבורה" : "Transit", transitIcon)),
                             ("permission-install-apps", new DialogBody.Permission(PermissionPrompt.InstallApps, [PermissionPrompt.InstallApps], false)),
                             ("permission-contacts", new DialogBody.Permission("android.permission-group.CONTACTS", ["android.permission.READ_CONTACTS"], false)),
                         })
                {
                    Volatile.Write(ref nextDialog, body);
                    Run(["--background"], settings, root, "ANDRUNA_MANAGER_SNAPSHOT_DIALOG", Path.Combine(output, $"{name}-{suffix}.png"));
                }

                // The chooser (ADR 0187): a share, and what the system asks by itself.
                ChooserTarget Target(string package, string en, string he, uint color, string detail = "") => new(
                    package, package + ".Main", language == "hebrew" ? he : en, detail, WriteIcon(Path.Combine(icons, package + ".png"), color));
                var chat = Target("com.example.chat", "Chat", "צ'אט", 0x6A1B9A, language == "hebrew" ? "הודעה" : "Message");
                var status = chat with { Activity = "com.example.chat.Status", Detail = language == "hebrew" ? "סטטוס" : "Status" };
                var notes = Target("com.example.notes", "Notes", "פתקים", 0x2E7D32);
                var windows = new ChooserTarget(string.Empty, "org.andruna.windowshandlers.WindowsHandler", "Outlook", string.Empty, string.Empty);
                foreach (var (name, body) in new (string, DialogBody)[]
                         {
                             ("chooser-share", new DialogBody.Chooser(language == "hebrew" ? "שיתוף הפתק" : "Share the note", [chat, status, notes], false)),
                             ("chooser-open", new DialogBody.Chooser(string.Empty, [notes, Target("com.example.bank", "Bank", "הבנק", 0x00838F), windows], true)),
                             ("chooser-none", new DialogBody.Chooser(string.Empty, [], false)),
                             ("take-picture", new DialogBody.TakePicture(work, true)),
                             ("accounts", new DialogBody.Accounts(["someone@example.org", "dana"], [string.Empty, language == "hebrew" ? "פתקים" : "Notes"])),
                             ("account-access", new DialogBody.AccountAccess("dana", language == "hebrew" ? "פתקים" : "Notes")),
                             ("media-request", new DialogBody.MediaRequest(MediaAction.Delete, 7, ["IMG_0001.jpg", "IMG_0002.jpg", "IMG_0003.jpg", "IMG_0004.jpg", "IMG_0005.jpg"])),
                             ("frame-image", new DialogBody.FrameImage(WriteIcon(Path.Combine(work, "framed.png"), 0x00838F), 1280, 720)),
                         })
                {
                    Volatile.Write(ref nextDialog, body);
                    Run(["--background"], settings, root, "ANDRUNA_MANAGER_SNAPSHOT_DIALOG", Path.Combine(output, $"{name}-{suffix}.png"));
                }

                // Choosing a location by hand (ADR 0136): the picker, with a city found.
                Volatile.Write(ref nextDialog, new DialogBody.Permission(
                    "android.permission-group.LOCATION", ["android.permission.ACCESS_FINE_LOCATION"], true, WindowsLocation.NoPosition));
                Run(["--background"], settings, root, "ANDRUNA_MANAGER_SNAPSHOT_PICKER", Path.Combine(output, $"location-picker-{suffix}.png"));

                // As a location indicator opens it, for an app with a long name.
                Run(["--choose-location", "com.example.maps", "--label", language == "hebrew"
                        ? "ניווט ותחבורה ציבורית בזמן אמת לכל הארץ - גרסה מורחבת לנהגים"
                        : "Real-time Navigation and Public Transport for the Whole Country - Extended Edition"],
                    settings, root, "ANDRUNA_MANAGER_SNAPSHOT_PICKER", Path.Combine(output, $"location-picker-long-{suffix}.png"));
            }
        }

        // Ends the Google account's waits, so the test sysd stops at once.
        google.Dispose();
        Directory.Delete(work, recursive: true);
    }

    /// <summary>
    /// Installation files with a report, and the report center (ADR 0266),
    /// against a report worker played on the loopback address.
    /// </summary>
    private static void RenderReportCenter(string language, string suffix, string settings, string root, string output)
    {
        var hebrew = language == "hebrew";
        var app = Path.Combine(root, "app", "com.example.notes");
        Directory.CreateDirectory(app);
        foreach (var (name, size) in new[] { ("base.apk", 24_000_000), ("split_config.x86_64.apk", 9_000_000) })
        {
            using var f = File.Create(Path.Combine(app, name));
            f.SetLength(size);
        }

        using var worker = new FakeReportWorker { PartBytes = 1 << 20, PartDelay = TimeSpan.FromMilliseconds(150) };
        string Row(int number, string title, int comments, string state = "open") =>
            $$"""{"number":{{number}},"title":{{JsonSerializer.Serialize(title)}},"state":"{{state}}","comments":{{comments}},"created":"2026-12-20T09:00:00Z","updated":"2026-12-23T18:30:00Z","from_app":true""";
        var body = """
            _Sent from the Andruna app. The text was written by the user; personal data was replaced before sending._

            ### What happened

            > פתחתי פתק חדש, כתבתי בו, והטקסט לא נשמר.
            > When I open it again it is empty.

            ### Environment

            | | |
            | --- | --- |
            | Andruna | 0.1.0-alpha.6 |
            | Windows | 10.0.26100 |
            | App | `com.example.notes` |

            <details><summary>Log</summary>

            ```
            E/Notes: could not save
            ```

            </details>
            """;
        var titles = hebrew
            ? new[] { "Problem with com.example.notes: פתק חדש לא נשמר", "Crash of org.example.maps: SIGSEGV", "Suggestion: ערכת נושא כהה לחלונות" }
            : new[] { "Problem with com.example.notes: a new note is not saved", "Crash of org.example.maps: SIGSEGV", "Suggestion: a dark theme for windows" };
        worker.Answer = r => r.Path.Split('?')[0] switch
        {
            "/issues" => (200, $$"""{"ok":true,"issues":[{{Row(42, titles[0], 2)}}},{{Row(41, titles[1], 1)}}},{{Row(39, titles[2], 0)}}}],"page":1,"more":true}"""),
            "/issues/42" => (200, """{"ok":true,"issue":""" + Row(42, titles[0], 2) + ""","url":"https://github.com/abaye123/andruna/issues/42","locked":false,"can_reply":true,"author":"user","name":null,"body":""" + JsonSerializer.Serialize(body) + "}}"),
            "/issues/42/comments" => (200, $$"""{"ok":true,"comments":[{"id":1,"created":"2026-12-21T10:00:00Z","author":"user","name":null,"reporter":true,"body":{{JsonSerializer.Serialize(hebrew ? "זה קורה רק בפתקים ארוכים." : "It happens only with long notes.")}}},{"id":2,"created":"2026-12-23T18:30:00Z","author":"developer","name":"abaye123","reporter":false,"body":{{JsonSerializer.Serialize((hebrew ? "תודה! זה **תוקן**, והתיקון יהיה בגרסה הבאה. פרטים: " : "Thank you! This is **fixed** and will be in the next version. Details: ") + "https://github.com/abaye123/andruna/releases ![picture](https://img.example.org/after.png)")}}}],"page":1,"more":false}"""),
            _ => null,
        };
        var follows = Path.Combine(root, "diagnostics", "my-reports.json");
        void Kept(bool news)
        {
            Directory.CreateDirectory(Path.GetDirectoryName(follows)!);
            File.WriteAllText(follows, $$"""
                { "issues": [
                  { "number": 42, "title": {{JsonSerializer.Serialize(titles[0])}}, "mine": true, "followed": true, "secret": "{{new string('a', 64)}}", "added": "2026-12-20T09:00:00Z", "open": true, "comments": 2, "updated": "2026-12-23T18:30:00Z", "seen_comments": {{(news ? 1 : 2)}}, "seen_open": true },
                  { "number": 39, "title": {{JsonSerializer.Serialize(titles[2])}}, "mine": false, "followed": true, "added": "2026-12-19T09:00:00Z", "open": true, "comments": 0, "seen_comments": 0, "seen_open": true } ] }
                """);
        }

        foreach (var (name, show, args, news, width, height) in new (string, string, string[], bool, int, int)[]
                 {
                     ("report-files", "files", ["--report", "com.example.notes"], false, 1080, 900),
                     ("report-files-narrow", "files", ["--report", "com.example.notes"], false, 640, 900),
                     ("report-sending", "sending", ["--report", "com.example.notes"], false, 1080, 620),
                     ("report-waiting", "sending", ["--report", "com.example.notes"], false, 1080, 620),
                     ("report-files-sent", "sending", ["--report", "com.example.notes"], false, 1080, 620),
                     ("center-list", string.Empty, ["--page", "reports"], false, 1080, 720),
                     ("center-narrow", string.Empty, ["--page", "reports"], true, 640, 720),
                     ("center-news", string.Empty, ["--page", "library"], true, 1080, 720),
                     ("center-mine", "mine", ["--page", "reports"], true, 1080, 720),
                     ("center-issue", "issue", ["--page", "reports"], true, 1080, 1100),
                     ("center-reply", "reply", ["--page", "reports"], true, 1080, 900),
                     ("center-offline", string.Empty, ["--page", "reports"], false, 1080, 720),
                 })
        {
            Kept(news);
            worker.Reset();
            worker.PartDelay = TimeSpan.FromMilliseconds(name == "report-files-sent" ? 1 : 150);
            worker.Cut = line => name switch
            {
                "report-waiting" => line.StartsWith("PUT /files/0/9?", StringComparison.Ordinal) ? 1000 : null,
                "center-offline" => 0,
                _ => null,
            };
            Run(args, settings, root, "ANDRUNA_MANAGER_SNAPSHOT", Path.Combine(output, $"{name}-{suffix}.png"), new Dictionary<string, string>
            {
                ["ANDRUNA_REPORT_ENDPOINT"] = worker.Endpoint.BaseUri.AbsoluteUri,
                ["ANDRUNA_REPORT_KEY"] = "screenshots",
                ["ANDRUNA_MANAGER_DEBUG_WIDTH"] = $"{width}",
                ["ANDRUNA_MANAGER_DEBUG_HEIGHT"] = $"{height}",
                ["ANDRUNA_MANAGER_DEBUG_REPORT_SHOW"] = show,
                ["ANDRUNA_MANAGER_DEBUG_REPORT_TEXT"] = hebrew ? "פתחתי פתק חדש, כתבתי בו, והטקסט לא נשמר." : "I opened a new note and wrote in it, and the text was not saved.",
            });
        }

        File.Delete(follows);
    }

    private static byte[] Delay(Func<byte[]> answer)
    {
        Thread.Sleep(500);
        return answer();
    }

    private static (string Package, string En, string He, uint Color, ulong Size) Demo(string package, string en, string he, uint color, ulong size) =>
        (package, en, he, color, size);

    internal static void Run(string[] args, string settings, string root, string variable, string png, IReadOnlyDictionary<string, string>? environment = null)
    {
        // ANDRUNA_SCREENSHOTS_ONLY=library,settings renders only images whose names start so.
        var only = Environment.GetEnvironmentVariable("ANDRUNA_SCREENSHOTS_ONLY");
        if (!string.IsNullOrEmpty(only) && !only.Split(',').Any(o => Path.GetFileName(png).StartsWith(o.Trim(), StringComparison.Ordinal)))
        {
            return;
        }

        var info = new ProcessStartInfo(ManagerExe()) { UseShellExecute = false };
        foreach (var a in args)
        {
            info.ArgumentList.Add(a);
        }

        info.Environment["ANDRUNA_MANAGER_INSTANCE"] = Instance;
        info.Environment["ANDRUNA_MANAGER_ROOT"] = root;
        info.Environment["ANDRUNA_MANAGER_SETTINGS"] = settings;
        info.Environment[variable] = png;
        foreach (var (name, value) in environment ?? new Dictionary<string, string>())
        {
            info.Environment[name] = value;
        }

        // The manager runs once per user and session: a start while the last
        // one is still ending would hand its request over and draw nothing.
        var deadline = DateTime.UtcNow + TimeSpan.FromSeconds(15);
        while (Process.GetProcessesByName("Andruna.Manager").Length > 0 && DateTime.UtcNow < deadline)
        {
            Thread.Sleep(100);
        }

        using var p = Process.Start(info)!;
        if (!p.WaitForExit(60_000))
        {
            p.Kill();
            throw new TimeoutException(png);
        }

        Assert.True(File.Exists(png), png);
    }

    /// <summary>A rounded square in one color with a lighter circle: a stand-in app icon.</summary>
    private static string WriteIcon(string path, uint rgb, int size = 96)
    {
        if (File.Exists(path))
        {
            return path;
        }

        var raw = new byte[size * ((size * 4) + 1)];
        for (var y = 0; y < size; y++)
        {
            var row = y * ((size * 4) + 1);
            for (var x = 0; x < size; x++)
            {
                var dx = Math.Max(Math.Abs(x - ((size - 1) / 2.0)) - ((size / 2) - 20.5), 0);
                var dy = Math.Max(Math.Abs(y - ((size - 1) / 2.0)) - ((size / 2) - 20.5), 0);
                var corner = (dx * dx) + (dy * dy) > 400;
                var circle = ((x - (size / 2)) * (x - (size / 2))) + ((y - (size / 2)) * (y - (size / 2))) < 22 * 22;
                var (r, g, b) = ((byte)(rgb >> 16), (byte)(rgb >> 8), (byte)rgb);
                if (circle)
                {
                    (r, g, b) = ((byte)((r + 255) / 2), (byte)((g + 255) / 2), (byte)((b + 255) / 2));
                }

                var o = row + 1 + (x * 4);
                (raw[o], raw[o + 1], raw[o + 2], raw[o + 3]) = (r, g, b, corner ? (byte)0 : (byte)255);
            }
        }

        using var compressed = new MemoryStream();
        using (var z = new ZLibStream(compressed, CompressionLevel.Optimal, leaveOpen: true))
        {
            z.Write(raw);
        }

        using var png = File.Create(path);
        png.Write([0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]);
        var header = new byte[13];
        BinaryPrimitives.WriteInt32BigEndian(header, size);
        BinaryPrimitives.WriteInt32BigEndian(header.AsSpan(4), size);
        header[8] = 8;
        header[9] = 6;
        Chunk(png, "IHDR", header);
        Chunk(png, "IDAT", compressed.ToArray());
        Chunk(png, "IEND", []);
        return path;
    }

    private static void Chunk(Stream s, string type, byte[] data)
    {
        var len = new byte[4];
        BinaryPrimitives.WriteInt32BigEndian(len, data.Length);
        s.Write(len);
        var typed = System.Text.Encoding.ASCII.GetBytes(type).Concat(data).ToArray();
        s.Write(typed);
        var crc = new byte[4];
        BinaryPrimitives.WriteUInt32BigEndian(crc, Crc32(typed));
        s.Write(crc);
    }

    private static uint Crc32(byte[] data)
    {
        var crc = 0xFFFFFFFFu;
        foreach (var b in data)
        {
            crc ^= b;
            for (var k = 0; k < 8; k++)
            {
                crc = (crc & 1) != 0 ? (crc >> 1) ^ 0xEDB88320u : crc >> 1;
            }
        }

        return ~crc;
    }
}
