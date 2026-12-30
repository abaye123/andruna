using System.IO.Compression;
using Andruna.Manager.Core.Diagnostics;
using Andruna.Manager.Core.Events;
using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Platform;
using Andruna.Manager.Core.Settings;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Tests;

/// <summary>Test doubles and fixtures for the product features.</summary>
internal static class TestServices
{
    public static AppPageServices AppPage(AndrunaPaths? paths = null, IAppLauncher? launcher = null, StartMenu? startMenu = null) => new(
        paths ?? new AndrunaPaths(Path.Combine(Path.GetTempPath(), "andruna-tests-none-" + Guid.NewGuid().ToString("N"))),
        launcher ?? new RecordingLauncher(),
        startMenu ?? new StartMenu(Path.Combine(Path.GetTempPath(), "andruna-tests-start-" + Guid.NewGuid().ToString("N")), @"C:\Andruna\andruna-launch.exe"),
        "en-US");

    /// <summary>A library with a recording launcher and a settings file of its own, unless given.</summary>
    public static LibraryViewModel Library(ServiceConnection service, IStrings strings, string locale = "en-US", IAppLauncher? launcher = null, SettingsStore? settings = null) => new(
        service,
        strings,
        launcher ?? new RecordingLauncher(),
        settings ?? new SettingsStore(Path.Combine(Path.GetTempPath(), "andruna-tests-none-" + Guid.NewGuid().ToString("N"), "manager.json")),
        locale);

    public static PackageInfo Info(string package, string label = "Example", ulong size = 2_500_000, bool launcher = true) => new(
        package, label, 7, "1.2", string.Empty, string.Empty, launcher ? [package + ".Main"] : [], 1_795_000_000_000, size, "Andruna." + package);

    /// <summary>A sysd that knows the package manager messages and answers them from these values.</summary>
    public static FakeSysd PackageSysd(IReadOnlyList<PackageInfo> infos, Func<uint, SysdRequest, byte[]?>? more = null) => new((id, req) =>
        more?.Invoke(id, req) ?? (req.Kind switch
        {
            SysdWire.Kind.ListPackageInfo => TestWire.Encode(new SysdResponse.PackageInfos(infos), id),
            _ => FakeSysd.Answer(id, req, infos.Select(i => i.Package).ToList()),
        }));
}

internal sealed class RecordingLauncher(bool ok = true) : IAppLauncher
{
    public List<string> Opened { get; } = [];

    public bool TryOpen(string package, string? activity, out string? error)
    {
        Opened.Add(LaunchExecutable.Target(package, activity));
        error = ok ? null : "andruna-launch.exe is missing";
        return ok;
    }

    public bool TryClick(string package, string notification, out string? error)
    {
        Opened.Add(LaunchExecutable.CommandLine(LaunchExecutable.ClickTarget(package, notification)));
        error = ok ? null : "andruna-launch.exe is missing";
        return ok;
    }

    public bool TryPress(NotificationPress press, out string? error)
    {
        Opened.Add(LaunchExecutable.CommandLine(LaunchExecutable.PressTarget(press)));
        error = ok ? null : "andruna-launch.exe is missing";
        return ok;
    }
}

internal sealed class RecordingToasts : IToastPresenter
{
    public List<ToastRequest> Shown { get; } = [];

    public List<(string Tag, string Group)> Removed { get; } = [];

    public List<ToastRequest> Updated { get; } = [];

    public void Show(ToastRequest toast) => Shown.Add(toast);

    public void UpdateProgress(ToastRequest toast) => Updated.Add(toast);

    public void Remove(string tag, string group) => Removed.Add((tag, group));
}

internal sealed class RecordingCrashes : ICrashPresenter
{
    public List<CrashReport> Reports { get; } = [];

    public void ShowCrash(CrashReport report) => Reports.Add(report);
}

internal sealed class RecordingSink : IEventSink
{
    public List<SysdEvent> Events { get; } = [];

    public void OnEvent(SysdEvent e)
    {
        lock (Events)
        {
            Events.Add(e);
        }
    }
}

public class LaunchRequestTests
{
    [Theory]
    [InlineData(new string[0], "library", null, null, false)]
    [InlineData(new[] { "--page", "settings" }, "settings", null, null, false)]
    [InlineData(new[] { "--app", "com.example.a" }, "app", "com.example.a", null, false)]
    [InlineData(new[] { "--diagnostics", "com.example.a" }, "diagnostics", "com.example.a", null, false)]
    [InlineData(new[] { @"C:\Downloads\My App.APK" }, "library", null, @"C:\Downloads\My App.APK", false)]
    [InlineData(new[] { "--install", @"C:\x\b.xapk" }, "library", null, @"C:\x\b.xapk", false)]
    [InlineData(new[] { "--background" }, "library", null, null, true)]
    [InlineData(new[] { @"C:\notes.txt" }, "library", null, null, false)]
    public void Parse(string[] args, string page, string? package, string? file, bool background) =>
        Assert.Equal(new LaunchRequest(page, package, file, background), LaunchRequest.Parse(args));

    /// <summary>sysd's request from a window's location indicator (ADR 0145).</summary>
    [Fact]
    public void Parse_ChooseLocation()
    {
        var r = LaunchRequest.Parse(["--choose-location", "com.example.maps", "--label", "Maps app"]);
        Assert.Equal("com.example.maps", r.ChooseLocation);
        Assert.Equal("Maps app", r.Label);
        Assert.False(r.Background);
        Assert.Null(LaunchRequest.Parse(["--choose-location"]).ChooseLocation);
    }

    [Theory]
    [InlineData(@"""C:\Program Files\Andruna\Andruna.Manager.exe"" ""C:\Users\a b\x.apk""", new[] { @"C:\Users\a b\x.apk" })]
    [InlineData(@"--page settings", new[] { "--page", "settings" })]
    [InlineData(@"a\\""b c"" d\e ""x\""y""", new[] { @"a\b c", @"d\e", @"x""y" })]
    [InlineData("", new string[0])]
    public void SplitCommandLine_FollowsWindowsRules(string line, string[] expected) =>
        Assert.Equal(expected, LaunchRequest.SplitCommandLine(line));
}

public class NotificationBridgeTests
{
    private static readonly KeyStrings Strings = new();

    private static (NotificationBridge Bridge, RecordingToasts Toasts, RecordingCrashes Crashes) Create() =>
        Create(p => p == "com.example.chat" ? "Chat" : null);

    private static (NotificationBridge Bridge, RecordingToasts Toasts, RecordingCrashes Crashes) Create(Func<string, string?> labels)
    {
        var toasts = new RecordingToasts();
        var crashes = new RecordingCrashes();
        return (new NotificationBridge(toasts, crashes, labels, Strings), toasts, crashes);
    }

    [Fact]
    public void Notification_BecomesAToast_ThatOpensTheApp()
    {
        var (bridge, toasts, _) = Create();

        bridge.OnEvent(new SysdEvent.NotificationPosted(1, 0, "com.example.chat", 3, "dm", "messages", "Dana", "Hi there"));

        var toast = Assert.Single(toasts.Shown);
        Assert.Equal(new ToastRequest("3:dm", "com.example.chat", "Dana", "Hi there", "Chat", "action=open;package=com.example.chat;id=3;tag=646d"), toast);
        Assert.Equal("com.example.chat", NotificationBridge.PackageToOpen(toast.Arguments));
    }

    private static readonly NotificationAction Reply = new(0, 0xAB, "Reply", "Message Dana");

    private static readonly NotificationAction Read = new(2, 7, "Mark read");

    [Fact]
    public void Actions_BecomeButtons_AndAPressComesBackWithItsText()
    {
        var (bridge, toasts, _) = Create();
        bridge.OnEvent(new SysdEvent.NotificationPosted(1, 0, "com.example.chat", 3, "dm", "c", "Dana", "Hi") { Actions = new(Reply, Read) });

        var toast = Assert.Single(toasts.Shown);
        Assert.Equal(
            [
                new ToastAction("Reply", "action=press;package=com.example.chat;id=3;tag=646d;index=0;key=000000ab;text=1", "reply0", "Message Dana"),
                new ToastAction("Mark read", "action=press;package=com.example.chat;id=3;tag=646d;index=2;key=00000007"),
            ],
            toast.Actions);
        Assert.Null(NotificationBridge.TargetToOpen(toast.Actions[0].Arguments));

        var typed = new Dictionary<string, string> { ["reply0"] = "On my way; 5=6", ["other"] = "x" };
        var press = NotificationBridge.PressedAction(toast.Actions[0].Arguments, typed)!;
        Assert.Equal(new NotificationPress("com.example.chat", 3, "646d", "0:000000ab", "On my way; 5=6"), press);
        Assert.True(press.Complete);
        // The typed text is not on the command line.
        Assert.Equal(["--notification", "3:646d", "--action", "0:000000ab", "--reply-stdin", "com.example.chat"], LaunchExecutable.PressTarget(press));

        var read = NotificationBridge.PressedAction(toast.Actions[1].Arguments, typed)!;
        Assert.Null(read.Text);
        Assert.True(read.Complete);
        Assert.Equal(["--notification", "3:646d", "--action", "2:00000007", "com.example.chat"], LaunchExecutable.PressTarget(read));

        // Nothing typed is nothing to send.
        Assert.False(NotificationBridge.PressedAction(toast.Actions[0].Arguments, new Dictionary<string, string>())!.Complete);

        // Windows took the toast away; it is back until the app cancels it.
        bridge.Restore(press);
        Assert.Equal(toast with { Quiet = true }, toasts.Shown[^1]);
        bridge.OnEvent(new SysdEvent.NotificationRemoved(2, 0, "com.example.chat", 3, "dm"));
        bridge.Restore(press);
        Assert.Equal(2, toasts.Shown.Count);
    }

    [Theory]
    [InlineData("action=press;package=../x;id=3;index=0;key=1")]
    [InlineData("action=press;package=com.example.a;index=0;key=1")]
    [InlineData("action=press;package=com.example.a;id=3;index=256;key=1")]
    [InlineData("action=press;package=com.example.a;id=3;index=0;key=x")]
    [InlineData("action=press;package=com.example.a;id=3;tag=zz;index=0;key=1")]
    [InlineData("action=open;package=com.example.a;id=3;index=0;key=1")]
    [InlineData("")]
    public void PressArguments_AreValidated(string arguments) =>
        Assert.Null(NotificationBridge.PressedAction(arguments, new Dictionary<string, string>()));

    [Fact]
    public void AppText_FitsAToast_WhateverItHolds()
    {
        var (bridge, toasts, _) = Create();
        var markup = string.Concat(Enumerable.Repeat("\"/><action content='x'\u0001\uD800", 200));
        bridge.OnEvent(new SysdEvent.NotificationPosted(1, 0, "com.example.chat", 1, new string('t', 200), "c", markup, markup, SubText: markup)
        {
            Actions = new([.. Enumerable.Range(0, 9).Select(i => new NotificationAction((byte)i, 1, markup + "\r\n", markup))]),
        });
        // A tag of the longest kind leaves no room for a button.
        bridge.OnEvent(new SysdEvent.NotificationPosted(2, 0, "com.example.chat", 2, new string('t', 1024), "c", "t", "x") { Actions = new(Reply, Read) });

        var toast = toasts.Shown[0];
        Assert.InRange(toast.Actions.Count, 1, NotificationBridge.MaxActions);
        var texts = toast.Actions.SelectMany(a => new[] { a.Title, a.Arguments, a.Placeholder })
            .Concat([toast.Title, toast.Text, toast.Attribution, toast.Arguments]).ToList();
        Assert.InRange(texts.Sum(ToastText.Cost), 1, ToastText.Budget);
        Assert.All(texts, t => Assert.True(t.All(c => System.Xml.XmlConvert.IsXmlChar(c))));
        Assert.All(toast.Actions, a => Assert.DoesNotContain('\n', a.Title));
        Assert.EndsWith("\u2026", toast.Text);
        Assert.Empty(toasts.Shown[1].Actions);
    }

    [Fact]
    public void ToastText_KeepsWhatIsFine()
    {
        Assert.Equal("a\n\uD83D\uDE00 b", ToastText.Clean("a\r\n\uD83D\uDE00\u0007b", 10));
        Assert.Equal("ab\u2026", ToastText.Clean("ab\uD83D\uDE00cd", 4));
        Assert.Equal("a b", ToastText.Line(" a\r\n b\t", 10));
    }

    [Fact]
    public void ProgressWithOtherButtons_IsShownAgain()
    {
        var (bridge, toasts, _) = Create();
        SysdEvent.NotificationPosted At(double value, params NotificationAction[] actions) =>
            new(1, 0, "com.example.chat", 5, string.Empty, "c", "Download", "x", Importance: 2, Progress: new NotificationProgress(value)) { Actions = new(actions) };
        bridge.OnEvent(At(0.1, Read));
        bridge.OnEvent(At(0.2, Read));
        bridge.OnEvent(At(0.3, Reply));
        Assert.Single(toasts.Updated);
        Assert.Equal(2, toasts.Shown.Count);
        Assert.Equal("Reply", toasts.Shown[^1].Actions[0].Title);
    }

    [Fact]
    public void NotificationClick_NamesTheNotification_WithItsIcon()
    {
        var (bridge, toasts, _) = Create();
        var icon = new PngImage([0x89, (byte)'P', (byte)'N', (byte)'G', 0x0d, 0x0a, 0x1a, 0x0a]);

        bridge.OnEvent(new SysdEvent.NotificationPosted(1, 0, "com.example.chat", 3, string.Empty, "messages", "Dana", "Hi", 4, "com.example.chat.ThreadActivity", icon));

        var toast = Assert.Single(toasts.Shown);
        Assert.Equal("action=open;package=com.example.chat;id=3", toast.Arguments);
        Assert.Equal(("com.example.chat", "3"), NotificationBridge.TargetToOpen(toast.Arguments));
        Assert.Equal(icon, toast.Icon);
        Assert.False(toast.Silent);
    }

    [Fact]
    public void Importance_NoneIsNotShown_LowIsSilent()
    {
        var (bridge, toasts, _) = Create();

        bridge.OnEvent(new SysdEvent.NotificationPosted(1, 0, "com.example.chat", 1, string.Empty, "c", "t", "x", Importance: 0));
        bridge.OnEvent(new SysdEvent.NotificationPosted(2, 0, "com.example.chat", 2, string.Empty, "c", "t", "x", Importance: 2));

        var toast = Assert.Single(toasts.Shown);
        Assert.True(toast.Silent);
        Assert.Equal(("com.example.chat", "2"), NotificationBridge.TargetToOpen(toast.Arguments));
    }

    [Theory]
    [InlineData("action=open;package=com.example.a;id=-5;tag=742031", "-5:742031")]
    [InlineData("action=open;package=com.example.a;id=7", "7")]
    [InlineData("action=open;package=com.example.a", null)]
    [InlineData("action=open;package=com.example.a;activity=com.example.a.Main", null)]
    [InlineData("action=open;package=com.example.a;id=x;tag=74", null)]
    [InlineData("action=open;package=com.example.a;id=1;tag=7", null)]
    [InlineData("action=open;package=com.example.a;id=1;tag=--quiet ", null)]
    public void ClickedNotification_IsValidated(string args, string? notification) =>
        Assert.Equal(("com.example.a", notification), NotificationBridge.TargetToOpen(args));

    [Fact]
    public void ClickArguments_KeepAnyTag_AndOnlyOpenTheAppForAVeryLongOne()
    {
        Assert.Equal("action=open;package=com.example.a;id=-5;tag=613b623dd790", NotificationBridge.ClickArguments("com.example.a", -5, "a;b=א"));
        Assert.Equal("action=open;package=com.example.a", NotificationBridge.ClickArguments("com.example.a", 1, new string('x', 1025)));
        Assert.Equal(["--notification", "-5:613b", "com.example.a"], LaunchExecutable.ClickTarget("com.example.a", "-5:613b"));
    }

    [Fact]
    public void Progress_MovesInPlace_AndItsEndIsShown()
    {
        var (bridge, toasts, _) = Create();
        SysdEvent.NotificationPosted At(double? value, string text, string title = "Download") =>
            new(1, 0, "com.example.chat", 5, string.Empty, "c", title, text, Importance: 2, Progress: new NotificationProgress(value));

        bridge.OnEvent(At(null, "Starting"));
        for (var i = 0; i <= 100; i++)
        {
            bridge.OnEvent(At(i / 100.0, $"{i}%"));
        }

        bridge.OnEvent(At(1, "100%") with { Progress = null, Text = "Done" });

        // The bar of unknown length, the one with a value, the end: only the
        // first pops up. The steps between go to the same notification.
        Assert.Equal([false, true, true], toasts.Shown.Select(t => t.Quiet));
        Assert.Equal(["Starting", "0%", "Done"], toasts.Shown.Select(t => t.Text));
        Assert.Equal(100, toasts.Updated.Count);
        Assert.Equal(new NotificationProgress(1), toasts.Updated[^1].Progress);
        Assert.Equal(0, bridge.Throttled);
    }

    [Fact]
    public void Updates_AlertAgain_UnlessTheAppAsksForOnce()
    {
        var (bridge, toasts, _) = Create();
        var posted = new SysdEvent.NotificationPosted(1, 0, "com.example.chat", 5, string.Empty, "c", "Dana", "Hi");

        bridge.OnEvent(posted);
        bridge.OnEvent(posted with { Text = "Hi again" });
        bridge.OnEvent(posted with { Text = "Still here", AlertOnce = true });
        bridge.OnEvent(new SysdEvent.NotificationRemoved(2, 0, "com.example.chat", 5, string.Empty));
        bridge.OnEvent(posted with { AlertOnce = true });

        Assert.Equal([false, false, true, false], toasts.Shown.Select(t => t.Quiet));
    }

    [Fact]
    public void PictureAndSubText_AreShown()
    {
        var (bridge, toasts, _) = Create();
        var picture = new PictureImage([0xFF, 0xD8, 0xFF, 0xE0]);

        bridge.OnEvent(new SysdEvent.NotificationPosted(1, 0, "com.example.chat", 5, string.Empty, "c", "Dana", "Photo", SubText: "dana@example.com", Picture: picture));

        var toast = Assert.Single(toasts.Shown);
        Assert.Equal("Chat \u00B7 dana@example.com", toast.Attribution);
        Assert.Equal(picture, toast.Picture);
    }

    [Fact]
    public void Images_AreFiles_DeletedWhenOld()
    {
        var dir = Path.Combine(Path.GetTempPath(), "andruna-images-" + Guid.NewGuid().ToString("N"));
        try
        {
            var images = new NotificationImages(dir);
            Assert.Equal(0, images.DeleteOld(DateTime.UtcNow));
            var jpeg = images.FileOf([0xFF, 0xD8, 0xFF, 0xE0]);
            var png = images.FileOf([0x89, (byte)'P', (byte)'N', (byte)'G']);
            Assert.Equal(".jpg", Path.GetExtension(jpeg));
            Assert.Equal(".png", Path.GetExtension(png));
            Assert.Equal(png, images.FileOf([0x89, (byte)'P', (byte)'N', (byte)'G']));

            File.SetLastWriteTimeUtc(jpeg!, DateTime.UtcNow - NotificationImages.Kept - TimeSpan.FromHours(1));
            Assert.Equal(1, images.DeleteOld(DateTime.UtcNow));
            Assert.False(File.Exists(jpeg));
            Assert.True(File.Exists(png));
        }
        finally
        {
            Directory.Delete(dir, recursive: true);
        }
    }

    [Fact]
    public void Microphone_BlockedTellsThatTheAppWasClosed()
    {
        var (bridge, toasts, _) = Create();

        bridge.OnEvent(new SysdEvent.MicrophoneInUse(1, 0, "com.example.chat", false));
        bridge.OnEvent(new SysdEvent.MicrophoneBlocked(2, 0, "com.example.chat"));

        var toast = Assert.Single(toasts.Shown);
        Assert.Equal(NotificationBridge.MicrophoneBlockedTag, toast.Tag);
        Assert.Equal("com.example.chat", toast.Group);
        Assert.Equal("MicrophoneBlockedTitle:Chat", toast.Title);
        Assert.Equal("MicrophoneBlockedText", toast.Text);
        Assert.False(toast.Silent);
        Assert.Equal("com.example.chat", NotificationBridge.PackageToOpen(toast.Arguments));
    }

    [Fact]
    public void Microphone_InUseShowsASilentNotice_RemovedWhenItStops()
    {
        var (bridge, toasts, _) = Create();

        bridge.OnEvent(new SysdEvent.MicrophoneInUse(1, 0, "com.example.chat", true));
        bridge.OnEvent(new SysdEvent.MicrophoneInUse(2, 0, "com.example.chat", false));

        var toast = Assert.Single(toasts.Shown);
        Assert.Equal(NotificationBridge.MicrophoneTag, toast.Tag);
        Assert.Equal("com.example.chat", toast.Group);
        Assert.Equal("MicrophoneInUseTitle:Chat", toast.Title);
        Assert.Equal("MicrophoneInUseText", toast.Text);
        Assert.True(toast.Silent);
        Assert.Equal("com.example.chat", NotificationBridge.PackageToOpen(toast.Arguments));
        Assert.Equal([(NotificationBridge.MicrophoneTag, "com.example.chat")], toasts.Removed);
    }

    [Fact]
    public void Removal_RemovesTheSameTagAndGroup_EmptyTitleUsesTheLabel()
    {
        var (bridge, toasts, _) = Create();

        bridge.OnEvent(new SysdEvent.NotificationPosted(1, 0, "com.example.chat", 9, string.Empty, "c", " ", "x"));
        bridge.OnEvent(new SysdEvent.NotificationRemoved(2, 0, "com.example.chat", 9, string.Empty));

        Assert.Equal("Chat", toasts.Shown[0].Title);
        Assert.Equal([(toasts.Shown[0].Tag, toasts.Shown[0].Group)], toasts.Removed);
    }

    [Fact]
    public void LongIdentities_FitWindowsLimits_AndStayDistinct()
    {
        var longTag = new string('t', 200);
        var a = NotificationBridge.TagFor(1, longTag);
        var b = NotificationBridge.TagFor(1, longTag + "x");
        var group = NotificationBridge.GroupFor("com." + new string('a', 100) + ".app");

        Assert.True(a.Length <= 64 && b.Length <= 64 && group.Length <= 64);
        Assert.NotEqual(a, b);
    }

    [Fact]
    public void AnAppPostingTooMuch_IsThrottled()
    {
        var (bridge, toasts, _) = Create();
        for (var i = 0; i < NotificationBridge.MaxToastsPerMinute + 5; i++)
        {
            bridge.OnEvent(new SysdEvent.NotificationPosted((ulong)i, 0, "com.example.chat", i, string.Empty, "c", "t", "x"));
        }

        bridge.OnEvent(new SysdEvent.NotificationPosted(99, 0, "org.example.other", 1, string.Empty, "c", "t", "x"));

        Assert.Equal(NotificationBridge.MaxToastsPerMinute + 1, toasts.Shown.Count);
        Assert.Equal(5, bridge.Throttled);
    }

    [Theory]
    [InlineData(0xC0000005u, "", "CrashReasonAccessViolation")]
    [InlineData(0xC00000FDu, "", "CrashReasonStackOverflow")]
    [InlineData(1u, "", "CrashReasonExitCode:0x00000001")]
    [InlineData(1u, "java.lang.NullPointerException", "CrashReasonApp:java.lang.NullPointerException")]
    public void Crash_OpensTheDialog_WithAPlainReason(uint code, string reason, string explanation)
    {
        var (bridge, _, crashes) = Create();
        bridge.CrashesFromEvents = true;

        bridge.OnEvent(new SysdEvent.AppCrashed(5, 1_795_000_000_000, "com.example.chat", 77, code, reason));

        var report = Assert.Single(crashes.Reports);
        Assert.Equal("CrashTitle:Chat", report.Title);
        Assert.Equal(explanation, report.Explanation);
        Assert.Equal(77u, report.Pid);
    }

    [Fact]
    public void Crash_IsLeftToTheDialogQueue_ByDefault()
    {
        var (bridge, _, crashes) = Create();

        bridge.OnEvent(new SysdEvent.AppCrashed(5, 0, "com.example.chat", 77, 1, string.Empty));

        Assert.Empty(crashes.Reports);
    }

    [Theory]
    [InlineData("action=open;package=com.example.a", "com.example.a")]
    [InlineData("package=com.example.a;action=open", "com.example.a")]
    [InlineData("action=open;package=..\\evil", null)]
    [InlineData("action=delete;package=com.example.a", null)]
    [InlineData("", null)]
    public void ClickArguments_AreValidated(string args, string? package) =>
        Assert.Equal(package, NotificationBridge.PackageToOpen(args));
}

public class EventPumpTests
{
    [Fact]
    public async Task StartsAtTheCurrentPosition_ThenDeliversNewEvents_InOrder()
    {
        var requests = new List<SysdRequest>();
        var crash = new SysdEvent.AppCrashed(6, 0, "a.b", 1, 1, string.Empty);
        var posted = new SysdEvent.NotificationPosted(7, 0, "a.b", 1, string.Empty, "c", "t", "x");
        await using var sysd = new FakeSysd((id, req) =>
        {
            lock (requests)
            {
                requests.Add(req);
            }

            var batch = req.After switch
            {
                ulong.MaxValue => new SysdEventBatch(9, 5, false, []),
                5 => new SysdEventBatch(9, 7, false, [crash, posted]),
                _ => new SysdEventBatch(9, req.After, false, []),
            };
            return TestWire.Encode(new SysdResponse.Events(batch), id);
        });
        using var client = sysd.Client();
        var sink = new RecordingSink();
        var pump = new EventPump(client, sink, TimeSpan.FromMilliseconds(10), waitMs: 50);
        using var cts = new CancellationTokenSource();

        var run = pump.RunAsync(() => true, cts.Token);
        // The events are delivered, and the pump has asked for the next ones.
        int Asked()
        {
            lock (requests)
            {
                return requests.Count;
            }
        }

        while (pump.Delivered < 2 || Asked() < 3)
        {
            await Task.Delay(10);
        }

        cts.Cancel();
        Assert.Equal(EventPumpEnd.Cancelled, await run);
        Assert.Equal([crash, posted], sink.Events);
        lock (requests)
        {
            Assert.Equal((0ul, ulong.MaxValue, 0u), (requests[0].Epoch, requests[0].After, requests[0].TimeoutMs));
            Assert.Equal((9ul, 5ul, 50u), (requests[1].Epoch, requests[1].After, requests[1].TimeoutMs));
            Assert.Equal(7ul, requests[2].After);
        }
    }

    [Fact]
    public async Task OlderService_EndsThePump_AsUnsupported()
    {
        await using var sysd = FakeSysd.Running();
        using var client = sysd.Client();

        var end = await new EventPump(client, new RecordingSink()).RunAsync(() => true, CancellationToken.None);

        Assert.Equal(EventPumpEnd.Unsupported, end);
    }

    [Fact]
    public async Task NoService_EndsThePump_WhenNotAskedToWait()
    {
        using var client = new SysdClient("andruna-test-absent-" + Guid.NewGuid().ToString("N"), TimeSpan.FromMilliseconds(50));

        var end = await new EventPump(client, new RecordingSink()).RunAsync(() => false, CancellationToken.None);

        Assert.Equal(EventPumpEnd.ServiceGone, end);
    }
}

public class InstallViewModelTests
{
    private static readonly KeyStrings Strings = new();

    private static readonly PackageDetails Details = new(
        "com.example.app", 7, "1.2", "Example", 21, 34, string.Concat(Enumerable.Repeat("ab", 32)), 2,
        ["android.permission.INTERNET", "android.permission.CAMERA", "com.example.CUSTOM"], [], string.Empty, 0, string.Empty);

    [Fact]
    public async Task Inspect_ShowsDetails_ThenInstalls()
    {
        var installed = new List<IReadOnlyList<string>>();
        await using var sysd = TestServices.PackageSysd([], (id, req) => req.Kind switch
        {
            SysdWire.Kind.InspectPackage => TestWire.Encode(new SysdResponse.Details(Details), id),
            SysdWire.Kind.InstallPackage => Record(req, id),
            _ => null,
        });
        byte[] Record(SysdRequest req, uint id)
        {
            installed.Add(req.Paths!);
            return TestWire.Encode(new SysdResponse.Installed(new InstallOutcome("com.example.app", 7, "1.2", false, CompileStatus.Unavailable, "no compiler", 1)), id);
        }

        var vm = new InstallViewModel(@"C:\Downloads\example.apk", new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings, "he-IL");

        await vm.InspectAsync();

        Assert.Equal(InstallStage.Confirm, vm.Stage);
        Assert.True(vm.CanInstall);
        Assert.Equal("Example", vm.Label);
        Assert.Equal("InstallVersionNew:\u20661.2\u2069|7", vm.VersionText);
        Assert.StartsWith("InstallSigner:⁦ABAB ABAB", vm.SignerText, StringComparison.Ordinal);
        Assert.Equal("InstallActionInstall", vm.ActionText);

        // The sensitive permission first, then the known one, then the app's own.
        Assert.Equal(["android.permission.CAMERA", "android.permission.INTERNET", "com.example.CUSTOM"], vm.PermissionList.Select(p => p.Name));
        Assert.Equal("Perm_CAMERA", vm.PermissionList[0].Description);
        Assert.Equal("PermOther", vm.PermissionList[2].Description);

        await vm.InstallAsync();

        Assert.Equal(InstallStage.Done, vm.Stage);
        Assert.Equal([@"C:\Downloads\example.apk"], Assert.Single(installed));
        Assert.Equal("InstallDoneInstalled:Example InstallCompileUnavailable", vm.StatusText);
    }

    [Fact]
    public async Task SeveralFiles_AreOneInstall()
    {
        var requests = new List<IReadOnlyList<string>>();
        await using var sysd = TestServices.PackageSysd([], (id, req) =>
        {
            if (req.Kind is SysdWire.Kind.InspectPackage or SysdWire.Kind.InstallPackage)
            {
                requests.Add(req.Paths!);
            }

            return req.Kind switch
            {
                SysdWire.Kind.InspectPackage => TestWire.Encode(new SysdResponse.Details(Details), id),
                SysdWire.Kind.InstallPackage => TestWire.Encode(new SysdResponse.Installed(new InstallOutcome("com.example.app", 7, "1.2", false, CompileStatus.Unavailable, "no compiler", 1)), id),
                _ => null,
            };
        });
        string[] files = [@"C:\Downloads\base.apk", @"C:\Downloads\split_config.x86_64.apk"];
        var vm = new InstallViewModel(files, new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings, "en-US");

        await vm.InspectAsync();
        await vm.InstallAsync();

        Assert.Equal(InstallStage.Done, vm.Stage);
        Assert.Equal("base.apk", vm.FileName);
        Assert.Equal(2, requests.Count);
        Assert.All(requests, r => Assert.Equal(files, r));
    }

    [Theory]
    [InlineData(@"C:\a\app.zip", true, false)]
    [InlineData(@"C:\a\app.XAPK", true, true)]
    [InlineData(@"C:\a\notes.txt", false, false)]
    public void ZipFiles_AreInstallable_ButNotPackageFiles(string path, bool installable, bool package)
    {
        Assert.Equal(installable, LaunchRequest.IsInstallableFile(path));
        Assert.Equal(package, LaunchRequest.IsPackageFile(path));
    }

    [Fact]
    public async Task Update_IsCalledUpdate()
    {
        await using var sysd = TestServices.PackageSysd([], (id, req) => req.Kind == SysdWire.Kind.InspectPackage
            ? TestWire.Encode(new SysdResponse.Details(Details with { InstalledVersionCode = 5 }), id)
            : null);
        var vm = new InstallViewModel("x.apk", new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings, "en-US");

        await vm.InspectAsync();

        Assert.Equal("InstallActionUpdate", vm.ActionText);
        Assert.Equal("InstallVersionUpdate:\u20661.2\u2069|7|5", vm.VersionText);
    }

    [Fact]
    public async Task OlderService_SaysInstallingIsNotAvailable_AndNamesTheFile()
    {
        await using var sysd = FakeSysd.Running();
        var vm = new InstallViewModel(@"C:\Users\someone\Downloads\app-release.apk", new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings, "en-US");

        await vm.InspectAsync();

        Assert.Equal(InstallStage.Unavailable, vm.Stage);
        Assert.False(vm.CanInstall);
        Assert.Equal(new UserMessage("InstallUnavailableTitle", "InstallUnavailableMessage:app-release.apk"), vm.Problem);
    }

    [Theory]
    [InlineData(SysdErrorCode.InvalidSignature, "SysdErrorInvalidSignature")]
    [InlineData(SysdErrorCode.SignerMismatch, "SysdErrorSignerMismatch")]
    [InlineData(SysdErrorCode.IncompatibleAbi, "SysdErrorIncompatibleAbi")]
    [InlineData(SysdErrorCode.EncryptedBundle, "SysdErrorEncryptedBundle")]
    [InlineData(SysdErrorCode.MixedPackages, "SysdErrorMixedPackages")]
    [InlineData(SysdErrorCode.MixedSigners, "SysdErrorMixedSigners")]
    [InlineData(SysdErrorCode.MissingBase, "SysdErrorMissingBase")]
    [InlineData(SysdErrorCode.MissingSplits, "SysdErrorMissingSplits")]
    [InlineData(SysdErrorCode.DuplicatePermission, "SysdErrorDuplicatePermission")]
    [InlineData(SysdErrorCode.KeptDataNewer, "SysdErrorKeptDataNewer")]
    [InlineData(SysdErrorCode.PermissionDowngrade, "SysdErrorPermissionDowngrade")]
    [InlineData(SysdErrorCode.SystemPackage, "SysdErrorSystemPackage")]
    public async Task Refusals_AreExplained(SysdErrorCode code, string message)
    {
        await using var sysd = TestServices.PackageSysd([], (id, req) => req.Kind == SysdWire.Kind.InspectPackage
            ? TestWire.Encode(new SysdResponse.Error(code, "detail"), id)
            : null);
        var vm = new InstallViewModel("x.apk", new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings, "en-US");

        await vm.InspectAsync();

        Assert.Equal(InstallStage.Failed, vm.Stage);
        Assert.Equal(new UserMessage("InstallFailedTitle", message), vm.Problem);
    }
}

public sealed class AppPageProductTests : IDisposable
{
    private static readonly KeyStrings Strings = new();
    private readonly string _dir = Path.Combine(Path.GetTempPath(), "andruna-tests-" + Guid.NewGuid().ToString("N"));

    public void Dispose()
    {
        if (Directory.Exists(_dir))
        {
            Directory.Delete(_dir, recursive: true);
        }
    }

    [Fact]
    public async Task ShowsDetails_Sizes_AndPermissionsReadBySysd()
    {
        var paths = new AndrunaPaths(_dir);
        Directory.CreateDirectory(paths.AppDir("com.example.app"));
        File.WriteAllText(Path.Combine(paths.AppDir("com.example.app"), "base.apk"), "x");
        Directory.CreateDirectory(Path.Combine(paths.DataDir("com.example.app"), "files"));
        File.WriteAllBytes(Path.Combine(paths.DataDir("com.example.app"), "files", "a.bin"), new byte[1500]);
        var inspected = new List<IReadOnlyList<string>>();
        await using var sysd = TestServices.PackageSysd([TestServices.Info("com.example.app")], (id, req) =>
        {
            if (req.Kind != SysdWire.Kind.InspectPackage)
            {
                return null;
            }

            inspected.Add(req.Paths!);
            return TestWire.Encode(new SysdResponse.Details(new PackageDetails(
                "com.example.app", 7, "1.2", "Example", 21, 34, "ab", 2, ["android.permission.INTERNET"], [], string.Empty, 7, string.Empty)), id);
        });
        var vm = new AppPageViewModel("com.example.app", new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings, TestServices.AppPage(paths));

        await vm.LoadAsync();

        Assert.Equal("Example", vm.Title);
        Assert.Equal("AppVersionFormat:\u20661.2 (7)\u2069", vm.VersionText);
        Assert.Equal("2.5 MB", vm.SizeText.Replace(',', '.'));
        Assert.Equal("1.5 KB", vm.DataSizeText.Replace(',', '.'));
        Assert.Equal([Path.Combine(paths.AppDir("com.example.app"), "base.apk")], Assert.Single(inspected));
        Assert.Equal("Perm_INTERNET", Assert.Single(vm.PermissionList).Description);
        Assert.True(vm.CanPin && vm.CanUninstall && vm.CanOpen);
    }

    [Fact]
    public async Task Open_RunsTheLauncher_PinCreatesTheStartShortcut()
    {
        var launcher = new RecordingLauncher();
        var startMenu = new StartMenu(Path.Combine(_dir, "Programs"), @"C:\Andruna\andruna-launch.exe");
        await using var sysd = TestServices.PackageSysd([TestServices.Info("com.example.app", "Ex: ample?")]);
        var vm = new AppPageViewModel("com.example.app", new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings,
            TestServices.AppPage(new AndrunaPaths(_dir), launcher, startMenu));
        await vm.LoadAsync();

        vm.Open();
        vm.PinToStart();

        Assert.Equal(["com.example.app"], launcher.Opened);
        Assert.Equal(new UserMessage("AppPinTitle", "AppPinMessage:Ex: ample?"), vm.Notice);
        var link = Path.Combine(_dir, "Programs", "Ex  ample.lnk");
        Assert.True(File.Exists(link));
        Assert.Equal(("com.example.app", "Andruna.com.example.app"), StartMenu.Read(link));
    }

    [Fact]
    public async Task Uninstall_KeepsDataWhenAsked_AndOlderServiceSaysNotAvailable()
    {
        var keep = new List<bool>();
        await using var sysd = TestServices.PackageSysd([TestServices.Info("com.example.app")], (id, req) =>
        {
            if (req.Kind != SysdWire.Kind.UninstallPackage)
            {
                return null;
            }

            keep.Add(req.KeepData);
            return TestWire.Encode(new SysdResponse.Uninstalled(), id);
        });
        var vm = new AppPageViewModel("com.example.app", new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings, TestServices.AppPage());
        await vm.LoadAsync();

        await vm.UninstallAsync(keepData: true);

        Assert.Equal([true], keep);
        Assert.Equal("AppUninstalledTitle", vm.Notice!.Title);
        Assert.False(vm.IsInstalled);

        await using var old = FakeSysd.Running("com.example.app");
        var vm2 = new AppPageViewModel("com.example.app", new ServiceConnection(old.Client(), new FakeHost(true)), Strings, TestServices.AppPage());
        await vm2.LoadAsync();
        await vm2.UninstallAsync(keepData: false);
        Assert.Equal("AppUninstallUnavailableTitle", vm2.Notice!.Title);
        Assert.False(vm2.CanUninstall);
    }

    [Fact]
    public async Task ClearCacheAndData_GoThroughSysd_AndMeasureTheDataAgain()
    {
        var asked = new List<(string Package, bool CacheOnly)>();
        var paths = new AndrunaPaths(_dir);
        var data = paths.DataDir("com.example.app");
        Directory.CreateDirectory(data);
        File.WriteAllBytes(Path.Combine(data, "prefs.xml"), new byte[2048]);
        await using var sysd = TestServices.PackageSysd([TestServices.Info("com.example.app")], (id, req) =>
        {
            if (req.Kind != SysdWire.Kind.ClearPackageData)
            {
                return null;
            }

            asked.Add((req.Package!, req.CacheOnly));
            if (!req.CacheOnly)
            {
                // sysd empties the data directory.
                File.Delete(Path.Combine(data, "prefs.xml"));
            }

            return TestWire.Encode(new SysdResponse.DataCleared(req.CacheOnly ? 1024u : 2048u), id);
        });
        var vm = new AppPageViewModel("com.example.app", new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings,
            TestServices.AppPage(paths));
        await vm.LoadAsync();
        Assert.True(vm.CanClearData);
        Assert.Equal("2 KB", vm.DataSizeText.Replace(',', '.'));

        await vm.ClearAsync(cacheOnly: true);
        Assert.Equal(new UserMessage("AppCacheClearedTitle", "AppCacheClearedMessage:Example|1 KB"), vm.Notice);

        await vm.ClearAsync(cacheOnly: false);
        Assert.Equal(new UserMessage("AppDataClearedTitle", "AppDataClearedMessage:Example|2 KB"), vm.Notice);
        Assert.Equal("0 B", vm.DataSizeText);
        Assert.Equal([("com.example.app", true), ("com.example.app", false)], asked);
        Assert.True(vm.CanClearData);
    }

    [Fact]
    public async Task ClearData_Refused_SaysWhy_OlderServiceSaysNotAvailable()
    {
        await using var sysd = TestServices.PackageSysd([TestServices.Info("com.example.app")], (id, req) =>
            req.Kind == SysdWire.Kind.ClearPackageData
                ? TestWire.Encode(new SysdResponse.Error(SysdErrorCode.Busy, "com.example.app did not stop"), id)
                : null);
        var vm = new AppPageViewModel("com.example.app", new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings, TestServices.AppPage());
        await vm.LoadAsync();

        await vm.ClearAsync(cacheOnly: false);

        Assert.Equal(new UserMessage("AppClearDataFailedTitle", "SysdErrorBusy"), vm.Notice);
        Assert.True(vm.CanClearData);

        await using var old = FakeSysd.Running("com.example.app");
        var vm2 = new AppPageViewModel("com.example.app", new ServiceConnection(old.Client(), new FakeHost(true)), Strings, TestServices.AppPage());
        await vm2.LoadAsync();
        await vm2.ClearAsync(cacheOnly: true);
        Assert.Equal("AppClearUnavailableTitle", vm2.Notice!.Title);
        Assert.False(vm2.CanClearData);
        Assert.True(vm2.ClearUnavailable);
    }

    [Fact]
    public void DevelopmentInstance_ReachesTheLauncherAndTheShortcut()
    {
        var root = Path.Combine(_dir, "dev root");
        string[] args = ["--instance", "manager-e2e", "--root", root];
        var startMenu = new StartMenu(Path.Combine(_dir, "start-menu"), @"C:\Andruna\andruna-launch.exe", args);

        var link = startMenu.Create(new AppShortcut("Example", "com.example.app", null, "Andruna.com.example.app", null));

        Assert.Equal(($"--instance manager-e2e --root \"{root}\" com.example.app", "Andruna.com.example.app"), StartMenu.Read(link));
        Assert.Equal(args, new LaunchExecutable(_dir, args).InstanceArguments);
        Assert.Equal(args, new InstalledServiceHost(_dir, args).Arguments);
        // CommandLineToArgvW rules: a trailing backslash before the closing quote is doubled.
        Assert.Equal(@"a ""b c"" d\ ""e\""f"" """" ""g h\\""", LaunchExecutable.CommandLine(["a", "b c", @"d\", "e\"f", "", @"g h\"]));
    }
}

public class LibraryProductTests
{
    private static readonly KeyStrings Strings = new();

    [Fact]
    public async Task ShowsLabels_Versions_Sizes_SortedByLabel_AndSearches()
    {
        await using var sysd = TestServices.PackageSysd([
            TestServices.Info("org.example.zeta", "Alpha Notes", 1_000),
            TestServices.Info("org.example.alpha", "Zeta Maps", 12_345_678),
        ]);
        var vm = TestServices.Library(new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings, "he-IL");

        await vm.RefreshAsync();

        Assert.False(vm.NamesOnly);
        Assert.Equal(["Alpha Notes", "Zeta Maps"], vm.Packages.Select(p => p.Label));
        Assert.Equal("\u20661.2 (7)\u2069", vm.Packages[0].VersionText);

        vm.SearchText = "maps";
        Assert.Equal(["org.example.alpha"], vm.Packages.Select(p => p.PackageName));
        vm.SearchText = "org.example.zeta";
        Assert.Equal(["Alpha Notes"], vm.Packages.Select(p => p.Label));
        vm.SearchText = "nothing";
        Assert.True(vm.ShowNoMatches);
        Assert.False(vm.ShowEmptyState);
    }

    [Fact]
    public async Task ListRows_ShowVersionAndSize()
    {
        await using var sysd = TestServices.PackageSysd([TestServices.Info("org.example.notes", "Notes", 12_345_678)]);
        var vm = TestServices.Library(new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings);

        await vm.RefreshAsync();

        Assert.Equal("⁦1.2 (7)⁩  ·  ⁦12.3 MB⁩", Assert.Single(vm.Packages).DetailText.Replace(',', '.'));
    }

    [Fact]
    public async Task Open_OnATile_RunsTheAppPagesLauncher_AndShowsItsFailure()
    {
        await using var sysd = TestServices.PackageSysd([TestServices.Info("org.example.notes", "Notes"), TestServices.Info("org.example.keyboard", "Keyboard", launcher: false)]);
        var service = new ServiceConnection(sysd.Client(), new FakeHost(true));
        var launcher = new RecordingLauncher();
        var library = TestServices.Library(service, Strings, launcher: launcher);
        var page = new AppPageViewModel("org.example.notes", service, Strings, TestServices.AppPage(launcher: launcher));
        await library.RefreshAsync();
        await page.LoadAsync();

        var notes = library.Packages.Single(p => p.PackageName == "org.example.notes");
        Assert.True(notes.OpenCommand.CanExecute(null));
        Assert.Equal("LibraryOpenApp:Notes", notes.OpenName);
        Assert.Equal("LibraryMoreActions:Notes", notes.MoreName);
        notes.OpenCommand.Execute(null);
        page.Open();

        // The same launcher, called the same way by both.
        Assert.Equal(["org.example.notes", "org.example.notes"], launcher.Opened);
        Assert.Null(library.Notice);

        // An app without a launcher activity cannot be opened, here or on its page.
        var keyboard = library.Packages.Single(p => p.PackageName == "org.example.keyboard");
        Assert.False(keyboard.CanOpen);
        Assert.False(keyboard.OpenCommand.CanExecute(null));
        keyboard.OpenCommand.Execute(null);
        Assert.Equal(2, launcher.Opened.Count);
        var keyboardPage = new AppPageViewModel("org.example.keyboard", service, Strings, TestServices.AppPage(launcher: launcher));
        await keyboardPage.LoadAsync();
        Assert.False(keyboardPage.CanOpen);

        // A failure says what the app page says.
        var failing = TestServices.Library(service, Strings, launcher: new RecordingLauncher(ok: false));
        await failing.RefreshAsync();
        failing.Packages.Single(p => p.PackageName == "org.example.notes").OpenCommand.Execute(null);
        Assert.Equal(new UserMessage("AppOpenFailedTitle", "AppOpenFailedMessage:Notes|andruna-launch.exe is missing"), failing.Notice);
        failing.DismissNotice();
        Assert.False(failing.HasNotice);
    }

    [Fact]
    public void View_IsSaved_AndRestoredByTheNextLibrary_KeepingOtherSettings()
    {
        var dir = Path.Combine(Path.GetTempPath(), "andruna-tests-" + Guid.NewGuid().ToString("N"));
        try
        {
            var store = new SettingsStore(Path.Combine(dir, "manager.json"));
            store.Save(new ManagerSettings { Theme = AppTheme.Dark });
            var service = new ServiceConnection(new SysdClient("andruna-test-absent-" + Guid.NewGuid().ToString("N"), TimeSpan.FromMilliseconds(100)), new FakeHost(false));

            var first = TestServices.Library(service, Strings, settings: store);
            Assert.True(first.IsGridView);
            var raised = new List<string?>();
            first.PropertyChanged += (_, e) => raised.Add(e.PropertyName);
            first.View = LibraryView.List;

            Assert.True(first.IsListView);
            Assert.Contains(nameof(LibraryViewModel.IsListView), raised);
            Assert.Equal(new ManagerSettings { Theme = AppTheme.Dark, LibraryView = LibraryView.List }, store.Load());
            Assert.Contains("\"library_view\": \"list\"", File.ReadAllText(store.Path));

            var next = TestServices.Library(service, Strings, settings: store);
            Assert.Equal(LibraryView.List, next.View);
            Assert.False(next.IsGridView);
        }
        finally
        {
            if (Directory.Exists(dir))
            {
                Directory.Delete(dir, recursive: true);
            }
        }
    }

    [Theory]
    [InlineData(0ul, "0 B")]
    [InlineData(999ul, "999 B")]
    [InlineData(1_500ul, "1.5 KB")]
    [InlineData(2_000_000_000ul, "2 GB")]
    public void Sizes_AreReadable(ulong bytes, string text) =>
        Assert.Equal(text, PackageList.FormatSize(bytes, System.Globalization.CultureInfo.InvariantCulture));
}

public sealed class DiagnosticsViewModelTests : IDisposable
{
    private static readonly KeyStrings Strings = new();
    private readonly string _dir = Path.Combine(Path.GetTempPath(), "andruna-tests-" + Guid.NewGuid().ToString("N"));

    public void Dispose()
    {
        if (Directory.Exists(_dir))
        {
            Directory.Delete(_dir, recursive: true);
        }
    }

    [Fact]
    public async Task ShowsService_Crashes_MissingFunctions_Logs_AndSavesAReport()
    {
        var paths = new AndrunaPaths(_dir);
        Directory.CreateDirectory(paths.Logs);
        File.WriteAllLines(Path.Combine(paths.Logs, "sysd.log"), Enumerable.Range(1, 300).Select(i => $"line {i}"));
        await using var sysd = TestServices.PackageSysd([TestServices.Info("com.example.app")], (id, req) => req.Kind switch
        {
            SysdWire.Kind.WaitEvents => TestWire.Encode(new SysdResponse.Events(new SysdEventBatch(3, 2, false, [
                new SysdEvent.NotificationPosted(1, 0, "com.example.app", 1, string.Empty, "c", "t", "x"),
                new SysdEvent.AppCrashed(2, 1_795_000_000_000, "com.example.app", 9, 0xC0000005, string.Empty),
            ])), id),
            SysdWire.Kind.GetMissingFunctions => TestWire.Encode(new SysdResponse.MissingFunctions(new MissingFunctionReport(5, [
                new("lx:epoll_pwait2", 1234), new("plain", 1)])), id),
            _ => null,
        });
        var vm = new DiagnosticsViewModel(new ServiceConnection(sysd.Client(), new FakeHost(true)), sysd.Client, paths, Strings, "en-US", "0.1.0");

        await vm.LoadAsync("com.example.app");

        Assert.True(vm.ServiceRunning);
        Assert.Equal("AboutServiceRunningFormat:\u200E0.1.0\u200E", vm.ServiceText);
        var crash = Assert.Single(vm.Crashes);
        Assert.Equal(("CrashTitle:Example", "CrashReasonAccessViolation"), (crash.Title, crash.Explanation));
        Assert.Equal(new DiagnosticsApp("com.example.app", "Example"), vm.SelectedApp);
        Assert.Equal(2, vm.MissingFunctions.Count);
        Assert.Equal(("lx", "epoll_pwait2"), (vm.MissingFunctions[0].Area, vm.MissingFunctions[0].Name));
        Assert.Equal((string.Empty, "plain"), (vm.MissingFunctions[1].Area, vm.MissingFunctions[1].Name));
        var lines = vm.LogText.Split(Environment.NewLine);
        Assert.Equal(DiagnosticsViewModel.LogLines, lines.Length);
        Assert.Equal("line 300", lines[^1]);
        vm.SelectedLog = 1;
        Assert.Equal("DiagLogEmpty", vm.LogText);

        var zip = Path.Combine(_dir, "report.zip");
        await vm.SaveReportAsync(zip);
        using var archive = ZipFile.OpenRead(zip);
        Assert.Equal(["logs/sysd.log", "summary.txt"], archive.Entries.Select(e => e.FullName).Order());
        using var summary = new StreamReader(archive.GetEntry("summary.txt")!.Open());
        var text = summary.ReadToEnd();
        Assert.Contains("lx:epoll_pwait2", text, StringComparison.Ordinal);
        Assert.Contains("CrashReasonAccessViolation", text, StringComparison.Ordinal);
    }

    /// <summary>
    /// A start that never reached an app (issue 3) shows only in the
    /// launcher's log: both a sent and a saved report carry it.
    /// </summary>
    [Fact]
    public async Task Reports_CarryTheLaunchersLog()
    {
        var paths = new AndrunaPaths(_dir);
        Directory.CreateDirectory(paths.Logs);
        File.WriteAllLines(Path.Combine(paths.Logs, "sysd.log"), ["ts=1 level=info event=listening"]);
        File.WriteAllLines(Path.Combine(paths.Logs, DiagnosticsViewModel.LaunchLogFile), [
            .. Enumerable.Range(1, 100).Select(i => $"ts={i} level=info event=launch package=com.example.old"),
            "ts=101 level=error event=launch_failed package=com.example.app error=sysd_timeout",
        ]);
        await using var sysd = FakeSysd.Running("com.example.app");
        var vm = new DiagnosticsViewModel(new ServiceConnection(sysd.Client(), new FakeHost(true)), sysd.Client, paths, Strings, "en-US", "0.1.0");
        await vm.LoadAsync();

        var sent = vm.BuildSendPayload(SendKind.Problem, "com.example.app", "it never opens").Log;
        Assert.Contains("== launch.log ==", sent, StringComparison.Ordinal);
        Assert.Contains("event=launch_failed package=com.example.app error=sysd_timeout", sent, StringComparison.Ordinal);
        Assert.Contains("== sysd.log ==", sent, StringComparison.Ordinal);
        Assert.DoesNotContain("ts=1 level=info event=launch ", sent, StringComparison.Ordinal);

        var zip = Path.Combine(_dir, "report.zip");
        await vm.SaveReportAsync(zip);
        using var archive = ZipFile.OpenRead(zip);
        Assert.Contains("logs/launch.log", archive.Entries.Select(e => e.FullName));
    }

    /// <summary>
    /// When the runtime never started there is no service to ask: a sent
    /// and a saved report still carry the logs there are, the installer's
    /// included, and a log another program holds unshared is named in the
    /// saved report instead of stopping it.
    /// </summary>
    [Fact]
    public async Task Reports_WithoutTheService_CarryTheInstallersLog()
    {
        var paths = new AndrunaPaths(_dir);
        Directory.CreateDirectory(paths.Logs);
        File.WriteAllLines(Path.Combine(paths.Logs, DiagnosticsViewModel.InstallerLogFile), [
            "ts=1 level=info event=setup_started version=0.1.0",
            "ts=2 level=error event=runtime_prepare_failed error=dex2oat_exited code=1",
        ]);
        var held = Path.Combine(paths.Logs, "host.log");
        File.WriteAllText(held, "ts=1 level=info event=held");
        var vm = new DiagnosticsViewModel(new ServiceConnection(new SysdClient("andruna-tests-none"), new FakeHost(false)), () => new SysdClient("andruna-tests-none"), paths, Strings, "en-US", "0.1.0");
        await vm.LoadAsync();

        var sent = vm.BuildSendPayload(SendKind.Problem, null, "the runtime does not start").Log;
        Assert.Contains("== installer.log ==", sent, StringComparison.Ordinal);
        Assert.Contains("event=runtime_prepare_failed", sent, StringComparison.Ordinal);

        var zip = Path.Combine(_dir, "report.zip");
        using (new FileStream(held, FileMode.Open, FileAccess.ReadWrite, FileShare.None))
        {
            await vm.SaveReportAsync(zip);
        }

        using var archive = ZipFile.OpenRead(zip);
        var names = archive.Entries.Select(e => e.FullName).ToList();
        Assert.Contains("summary.txt", names);
        Assert.Contains("logs/installer.log", names);
        Assert.Contains("logs/host.log.unreadable.txt", names);
    }

    [Fact]
    public async Task SavedReport_IsRedacted()
    {
        var paths = new AndrunaPaths(_dir);
        Directory.CreateDirectory(paths.Logs);
        File.WriteAllLines(Path.Combine(paths.Logs, "sysd.log"), [
            @"ts=1 level=info event=starting root=C:\Users\dana\AppData\Local\Andruna host=DESKTOP-7Q2",
            @"ts=2 level=error event=app_crashed package=com.example.app user=dana mail=dana@example.com",
            "ts=3 level=info event=quiet",
        ]);
        await using var sysd = FakeSysd.Running("com.example.app");
        var redaction = new RedactionContext("dana", "DESKTOP-7Q2", [@"C:\Users\dana"]);
        var vm = new DiagnosticsViewModel(new ServiceConnection(sysd.Client(), new FakeHost(true)), sysd.Client, paths, Strings, "en-US", "0.1.0-alpha.1", redaction);
        await vm.LoadAsync();

        // The fallback of "Send report": the .zip under the diagnostics folder.
        var zip = Path.Combine(vm.ReportsDirectory, "report.zip");
        await vm.SaveReportAsync(zip);
        using var archive = ZipFile.OpenRead(zip);
        using var log = new StreamReader(archive.GetEntry("logs/sysd.log")!.Open());
        var text = log.ReadToEnd();
        using var summaryReader = new StreamReader(archive.GetEntry("summary.txt")!.Open());
        var summary = summaryReader.ReadToEnd();
        Assert.Contains(@"root=%USERPROFILE%\AppData\Local\Andruna host=<pc>", text, StringComparison.Ordinal);
        Assert.Contains("event=app_crashed package=com.example.app user=<user> mail=<email>", text, StringComparison.Ordinal);
        Assert.Contains("Manager 0.1.0-alpha.1", summary, StringComparison.Ordinal);
        foreach (var secret in new[] { "dana", "DESKTOP-7Q2", "example.com" })
        {
            Assert.DoesNotContain(secret, text, StringComparison.OrdinalIgnoreCase);
            Assert.DoesNotContain(secret, summary, StringComparison.OrdinalIgnoreCase);
        }
    }

    [Fact]
    public async Task ShowsWhatProtectsAppKeys()
    {
        var paths = new AndrunaPaths(_dir);
        await using var sysd = FakeSysd.Running("com.example.app");
        var vm = new DiagnosticsViewModel(new ServiceConnection(sysd.Client(), new FakeHost(true)), sysd.Client, paths, Strings, "en-US", "0.1.0");

        await vm.LoadAsync();
        Assert.Equal(("DiagKeystoreUnknown", string.Empty), (vm.KeystoreText, vm.KeystoreDetail));

        Directory.CreateDirectory(paths.Diagnostics);
        File.WriteAllLines(Path.Combine(paths.Diagnostics, DataProtectionStatus.FileName), [
            "keystore=tpm",
            "keystore_detail=TPM-Version:2.0 -Level:0",
        ]);
        await vm.LoadAsync();
        Assert.Equal(("DiagKeystoreTpm", "TPM-Version:2.0 -Level:0"), (vm.KeystoreText, vm.KeystoreDetail));

        File.WriteAllLines(Path.Combine(paths.Diagnostics, DataProtectionStatus.FileName), [
            "keystore=software",
            "keystore_detail=no TPM",
        ]);
        await vm.LoadAsync();
        Assert.Equal(("DiagKeystoreSoftware", "no TPM"), (vm.KeystoreText, vm.KeystoreDetail));

        var zip = Path.Combine(_dir, "report.zip");
        await vm.SaveReportAsync(zip);
        using var archive = ZipFile.OpenRead(zip);
        using var summary = new StreamReader(archive.GetEntry("summary.txt")!.Open());
        Assert.Contains("Keystore: software (no TPM)", summary.ReadToEnd(), StringComparison.Ordinal);
    }

    [Fact]
    public async Task OlderService_SaysNotAvailable()
    {
        await using var sysd = FakeSysd.Running("com.example.app");
        var vm = new DiagnosticsViewModel(new ServiceConnection(sysd.Client(), new FakeHost(true)), sysd.Client, new AndrunaPaths(_dir), Strings, "en-US", "0.1.0");

        await vm.LoadAsync();

        Assert.Equal("AppNotAvailableYet", vm.CrashesNote);
        Assert.Equal("AppNotAvailableYet", vm.MissingNote);
        Assert.Equal("DiagLogEmpty", vm.LogText);
    }
}
