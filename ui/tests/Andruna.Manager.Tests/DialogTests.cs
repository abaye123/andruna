using System.Runtime.CompilerServices;
using Andruna.Manager.Core.Diagnostics;
using Andruna.Manager.Core.Dialogs;
using Andruna.Manager.Core.Events;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Tests;

/// <summary>The manager's codec for the system dialog messages (golden file <c>v1-dialogs.txt</c>, written by the Rust encoder).</summary>
public class DialogGoldenTests
{
    private static string Fixture([CallerFilePath] string here = "") => Path.GetFullPath(Path.Combine(
        Path.GetDirectoryName(here)!, "..", "..", "..", "crates", "andruna-ipc", "tests", "golden", "v1-dialogs.txt"));

    private static readonly Dictionary<string, (uint Id, byte[] Payload)> Golden = File.ReadAllLines(Fixture())
        .Where(l => l.Length > 0 && !l.StartsWith('#'))
        .Select(l => l.Split(' '))
        .ToDictionary(f => f[0], f => (uint.Parse(f[1]), Convert.FromHexString(f[2])));

    private static readonly DialogBody Camera = new DialogBody.Permission("android.permission-group.CAMERA", ["android.permission.CAMERA"], true);

    private static readonly ManualLocation Haifa = new(328_191_000, 349_983_000, 9_000, "חיפה, Israel");

    private static DialogBody.FilePicker Picker(PickerMode mode) => new(
        mode, ["image/*", "application/pdf"], ["*.png", "*.jpg", "*.pdf"], mode == PickerMode.Open,
        mode == PickerMode.Create ? "דוח.pdf" : string.Empty, @"C:\Users\user\Pictures");

    public static TheoryData<string, SysdRequest> Requests => new()
    {
        { "request.wait_dialog", SysdRequest.WaitDialog("he-IL", 25_000) },
        { "request.dialog_shown", SysdRequest.DialogShown(0x0102030405060708) },
        { "request.finish_dialog", SysdRequest.FinishDialog(5, DialogChoice.AllowOnce) },
        { "request.request_dialog_permission", SysdRequest.RequestDialog("com.example.camera", Camera, 60_000) },
        { "request.request_dialog_crash", SysdRequest.RequestDialog("com.example.app", new DialogBody.Crash(4242, 0xC0000005, "java.lang.IllegalStateException: boom"), 1000) },
        { "request.request_dialog_picker_open", SysdRequest.RequestDialog("com.example.notes", Picker(PickerMode.Open), 600_000) },
        { "request.request_dialog_picker_create", SysdRequest.RequestDialog("com.example.notes", Picker(PickerMode.Create), 600_000) },
        { "request.finish_picker", SysdRequest.FinishPicker(9, [@"C:\Users\user\Pictures\a.png", @"C:\Users\user\Pictures\תמונה.jpg"]) },
        { "request.request_dialog_camera_source", SysdRequest.RequestDialog("com.example.bank", new DialogBody.CameraSource("Integrated Camera"), 60_000) },
        { "request.request_dialog_chooser", SysdRequest.RequestDialog("com.example.bank", Share, 60_000) },
        { "request.request_dialog_accounts", SysdRequest.RequestDialog("com.example.mail", Accounts, 60_000) },
        { "request.request_dialog_frame_image", SysdRequest.RequestDialog("com.example.bank", FrameImage, 60_000) },
        { "request.request_dialog_take_picture", SysdRequest.RequestDialog("com.example.chat", TakePicture, 60_000) },
        { "request.get_location_settings", SysdRequest.GetLocationSettings("com.example.maps") },
        { "request.set_manual_location_app", SysdRequest.SetManualLocation("com.example.maps", Haifa) },
        { "request.set_manual_location_all_clear", SysdRequest.SetManualLocation(string.Empty, null) },
    };

    private static readonly DialogBody Accounts = new DialogBody.Accounts(["user@example.org", "dana"], [string.Empty, "Notes"]);

    private static readonly DialogBody FrameImage = new DialogBody.FrameImage(@"C:\Users\user\AppData\Local\Andruna\system\framing\1a2b.jpg", 1920, 1080);

    private static readonly DialogBody TakePicture = new DialogBody.TakePicture(@"C:\Users\user\AppData\Local\Andruna\system\captures\1a2b", true);

    private static readonly DialogBody Share = new DialogBody.Chooser(
        "שתף",
        [
            new ChooserTarget("com.example.mail", "com.example.mail.Compose", "Mail", "New message", @"C:\x\icon.png"),
            new ChooserTarget(string.Empty, "org.andruna.windowshandlers.WindowsHandler", "Outlook", string.Empty, string.Empty),
        ],
        true);

    public static TheoryData<string, SysdResponse> Responses => new()
    {
        {
            "response.dialogs_permission", new SysdResponse.Dialogs(new DialogBatch([3, 4], new SysdDialog(
                5, "com.example.camera", "מצלמה", @"C:\Andruna\app\com.example.camera\icon.png",
                new DialogBody.Permission("android.permission-group.CONTACTS", ["android.permission.READ_CONTACTS", "android.permission.WRITE_CONTACTS"], false))))
        },
        {
            "response.dialogs_location", new SysdResponse.Dialogs(new DialogBatch([], new SysdDialog(
                10, "com.example.maps", "Maps", string.Empty,
                new DialogBody.Permission(
                    "android.permission-group.LOCATION",
                    ["android.permission.ACCESS_FINE_LOCATION", "android.permission.ACCESS_COARSE_LOCATION"],
                    true,
                    WindowsLocation.NoPosition))))
        },
        { "response.location_settings", new SysdResponse.Location(new LocationSettings(WindowsLocation.Off, true, Haifa, null, LocationUses.Direct | LocationUses.Microg)) },
        { "response.location_settings_empty", new SysdResponse.Location(new LocationSettings(WindowsLocation.Available, false, null, Haifa)) },
        { "response.manual_location_set", new SysdResponse.ManualLocationSet() },
        { "response.dialogs_crash", new SysdResponse.Dialogs(new DialogBatch([], new SysdDialog(6, "com.example.app", "Example", string.Empty, new DialogBody.Crash(4242, 1, string.Empty)))) },
        { "response.dialogs_crash_details", new SysdResponse.Dialogs(new DialogBatch([], new SysdDialog(8, "com.example.app", "Example", string.Empty, new DialogBody.Crash(4244, 0xE0A00086, "fdsan", Details: "Version: 1.2 (34)\n#0 0x1 libc.so+0x1")))) },
        { "response.dialogs_closed", new SysdResponse.Dialogs(new DialogBatch([], new SysdDialog(7, "com.example.app", "Example", string.Empty, new DialogBody.Crash(4243, 3, "the app closed itself", Closed: true)))) },
        { "response.dialogs_not_opened", new SysdResponse.Dialogs(new DialogBatch([], new SysdDialog(14, "com.example.app", "Example", string.Empty, new DialogBody.Crash(4245, 1, "the app was not started: the app is disabled", Closed: true, Details: "Version: 1.2 (34)", NotOpened: true)))) },
        { "response.dialogs_empty", new SysdResponse.Dialogs(new DialogBatch([], null)) },
        { "response.dialog_shown_noted", new SysdResponse.DialogShownNoted() },
        { "response.dialog_finished", new SysdResponse.DialogFinished() },
        { "response.dialog_result", new SysdResponse.DialogResult(new DialogOutcome(DialogChoice.Deny, 41_250)) },
        { "response.dialogs_picker_tree", new SysdResponse.Dialogs(new DialogBatch([], new SysdDialog(9, "com.example.notes", "Notes", string.Empty, Picker(PickerMode.OpenTree)))) },
        {
            "response.pick_result", new SysdResponse.PickResult(new PickOutcome(52_000, [
                new PickedDocument("content://org.andruna.documents/document/0123456789abcdef0123456789abcdef", "תמונה.jpg", "image/jpeg", 48_213)]))
        },
        { "response.pick_result_cancelled", new SysdResponse.PickResult(new PickOutcome(0, [])) },
        { "response.dialogs_camera_source", new SysdResponse.Dialogs(new DialogBatch([], new SysdDialog(11, "com.example.bank", "Bank", string.Empty, new DialogBody.CameraSource("Integrated Camera")))) },
        { "response.dialogs_accounts", new SysdResponse.Dialogs(new DialogBatch([], new SysdDialog(15, "com.example.mail", "Mail", string.Empty, Accounts))) },
        { "response.dialogs_account_access", new SysdResponse.Dialogs(new DialogBatch([], new SysdDialog(17, "com.example.tasks", "Tasks", string.Empty, new DialogBody.AccountAccess("dana", "Notes")))) },
        { "response.dialogs_media_request", new SysdResponse.Dialogs(new DialogBatch([], new SysdDialog(18, "com.example.gallery", "Gallery", string.Empty, new DialogBody.MediaRequest(MediaAction.Delete, 3, ["a.jpg", "ד.jpg"])))) },
        {
            "response.dialogs_wifi_join", new SysdResponse.Dialogs(new DialogBatch([], new SysdDialog(17, "org.example.lamp", "Lamp", string.Empty, new DialogBody.WifiJoin(
                [new("Lamp-1", false, 4), new("מנורה", true, WifiJoinNetwork.NotHeard)], true))))
        },
        { "response.dialogs_frame_image", new SysdResponse.Dialogs(new DialogBatch([], new SysdDialog(17, "com.example.bank", "Bank", string.Empty, FrameImage))) },
        { "response.dialogs_take_picture", new SysdResponse.Dialogs(new DialogBatch([], new SysdDialog(16, "com.example.chat", "Chat", string.Empty, TakePicture))) },
        { "response.dialogs_chooser", new SysdResponse.Dialogs(new DialogBatch([], new SysdDialog(12, "com.example.bank", "Bank", string.Empty, Share))) },
        {
            "response.dialogs_install", new SysdResponse.Dialogs(new DialogBatch([], new SysdDialog(
                12, "org.example.store", "Store", @"C:\Andruna\app\org.example.store\icon.png",
                new DialogBody.Install(
                    "org.example.notes", "\u05e4\u05ea\u05e7\u05d9\u05dd", @"C:\Andruna\cache\inspect\0a1b\icon.png", "2.1", 21, "2.0", 20,
                    ["android.permission.INTERNET", "android.permission.CAMERA"], ["android.permission.CAMERA"]))))
        },
        {
            "response.dialogs_install_newer_data", new SysdResponse.Dialogs(new DialogBatch([], new SysdDialog(
                18, "org.example.store", "Store", string.Empty,
                new DialogBody.Install("org.example.notes", "Notes", string.Empty, "2.1", 21, string.Empty, 0, [], [], 30, "3.0"))))
        },
        {
            "response.dialogs_install_set", new SysdResponse.Dialogs(new DialogBatch([], new SysdDialog(
                15, "org.example.store", "Store", string.Empty,
                new DialogBody.InstallSet([
                    new("org.example.notes", "Notes", @"C:\Andruna\cache\inspect\0a1b\icon.png", "2.1", 21, "2.0", 20,
                        ["android.permission.CAMERA"], ["android.permission.CAMERA"]),
                    new("org.example.extra", "Extra", string.Empty, "1", 1, string.Empty, 0, [], []),
                ]))))
        },
        {
            "response.dialogs_uninstall", new SysdResponse.Dialogs(new DialogBatch([], new SysdDialog(
                13, "org.example.store", "Store", string.Empty, new DialogBody.Uninstall("org.example.notes", "Notes", string.Empty))))
        },
        {
            "response.dialogs_install_failed", new SysdResponse.Dialogs(new DialogBatch([], new SysdDialog(
                14, "org.example.store", "Store", string.Empty, new DialogBody.InstallFailed("org.example.notes", "Notes", string.Empty, 5))))
        },
        { "response.error_no_dialog_host", new SysdResponse.Error(SysdErrorCode.NoDialogHost, "no manager") },
        { "response.error_unknown_dialog", new SysdResponse.Error(SysdErrorCode.UnknownDialog, "x") },
        { "response.error_invalid_choice", new SysdResponse.Error(SysdErrorCode.InvalidChoice, "x") },
        { "response.error_dialog_timed_out", new SysdResponse.Error(SysdErrorCode.DialogTimedOut, "x") },
    };

    [Fact]
    public void Fixture_CoversEveryMessage()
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

        // The test server decodes what the client sends.
        var (gotId, decoded) = TestWire.DecodeRequest(payload);
        Assert.Equal(id, gotId);
        Assert.Equal(request.Kind, decoded.Kind);
        Assert.Equal(request.Dialog, decoded.Dialog);
        Assert.Equal(request.Paths ?? [], decoded.Paths ?? []);
        Assert.Equal(request.Location, decoded.Location);
        Assert.Equal(request.Package, decoded.Package);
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

    /// <summary>
    /// Answers that an older sysd writes shorter, and how many bytes shorter:
    /// the decoder takes them (LocationTests checks what it makes of them).
    /// </summary>
    private static readonly Dictionary<string, int> OlderForms = new()
    {
        // The ways the app asked for its location (ADR 0145, 2026-12-11).
        ["response.location_settings"] = 1,
        ["response.location_settings_empty"] = 1,
    };

    [Fact]
    public void Decoder_RejectsEveryTruncation_AndTrailingBytes()
    {
        foreach (var (name, payload) in Golden.Where(g => g.Key.StartsWith("response.")).Select(g => (g.Key, g.Value.Payload)))
        {
            for (var cut = 0; cut < payload.Length; cut++)
            {
                if (OlderForms.TryGetValue(name, out var shorter) && cut == payload.Length - shorter)
                {
                    SysdWire.DecodeResponse(payload.AsSpan(0, cut));
                    continue;
                }

                Assert.Throws<SysdProtocolException>(() => SysdWire.DecodeResponse(payload.AsSpan(0, cut)));
            }

            Assert.Throws<SysdProtocolException>(() => SysdWire.DecodeResponse([.. payload, 0]));
        }
    }

    [Fact]
    public void UnknownDialogTypes_AreSkipped()
    {
        var payload = TestWire.Encode(new SysdResponse.Dialogs(new DialogBatch([], new SysdDialog(1, "a.b", "A", string.Empty, new DialogBody.Unknown(77)))), 3);
        var (_, r) = SysdWire.DecodeResponse(payload);
        Assert.Equal(new DialogBody.Unknown(77), ((SysdResponse.Dialogs)r).Value.Dialog!.Body);
    }
}

internal sealed class RecordingDialogs : IDialogPresenter
{
    public List<(DialogSession Session, PermissionPrompt Prompt)> Permissions { get; } = [];

    public List<(DialogSession Session, CrashReport Report)> Crashes { get; } = [];

    public List<ulong> Closed { get; } = [];

    public void ShowPermission(DialogSession session, PermissionPrompt prompt)
    {
        lock (this)
        {
            Permissions.Add((session, prompt));
        }
    }

    public void ShowCrash(DialogSession session, CrashReport report)
    {
        lock (this)
        {
            Crashes.Add((session, report));
        }
    }

    public List<(DialogSession Session, FilePickerPrompt Prompt)> Pickers { get; } = [];

    public void ShowFilePicker(DialogSession session, FilePickerPrompt prompt)
    {
        lock (this)
        {
            Pickers.Add((session, prompt));
        }
    }

    public List<(DialogSession Session, DialogBody.SignInOffer Offer)> Offers { get; } = [];

    public void ShowSignInOffer(DialogSession session, DialogBody.SignInOffer offer)
    {
        lock (this)
        {
            Offers.Add((session, offer));
        }
    }

    public List<(DialogSession Session, SavePasswordPrompt Prompt)> Saves { get; } = [];

    public void ShowSavePassword(DialogSession session, SavePasswordPrompt prompt)
    {
        lock (this)
        {
            Saves.Add((session, prompt));
        }
    }

    public List<(DialogSession Session, InstallRequestPrompt Prompt)> Installs { get; } = [];

    public void ShowTakePicture(DialogSession session, TakePicturePrompt prompt) => session.FinishPicked([Path.Combine(prompt.Folder, TakePicturePrompt.FileName)]);

    public void ShowFrameImage(DialogSession session, FrameImagePrompt prompt) => session.FinishPicked([new ImageFraming(100, 100, prompt.Width, prompt.Height).Answer()]);

    public void ShowInstallRequest(DialogSession session, InstallRequestPrompt prompt)
    {
        lock (this)
        {
            Installs.Add((session, prompt));
        }
    }

    public List<(DialogSession Session, ChooserPrompt Prompt)> Choosers { get; } = [];

    public void ShowChooser(DialogSession session, ChooserPrompt prompt)
    {
        lock (this)
        {
            Choosers.Add((session, prompt));
        }
    }

    public void Close(ulong id)
    {
        lock (this)
        {
            Closed.Add(id);
        }
    }
}

public class DialogPumpTests
{
    private static readonly KeyStrings Strings = new();

    private static readonly DialogBody Camera = new DialogBody.Permission("android.permission-group.CAMERA", ["android.permission.CAMERA"], true);

    private static async Task Until(Func<bool> condition)
    {
        var start = DateTime.UtcNow;
        while (!condition())
        {
            Assert.True(DateTime.UtcNow - start < TimeSpan.FromSeconds(10), "timed out");
            await Task.Delay(10);
        }
    }

    /// <summary>
    /// A fake sysd with one queued permission dialog, a crash dialog and a
    /// cancellation: the pump shows them, reports the first frame and the
    /// choice on its second connection, and closes the cancelled one.
    /// </summary>
    [Fact]
    public async Task ShowsDialogs_ReportsShownAndChoice_ClosesCancelled()
    {
        var reports = new List<SysdRequest>();
        var polls = 0;
        await using var sysd = new FakeSysd((id, req) =>
        {
            switch (req.Kind)
            {
                case SysdWire.Kind.WaitDialog:
                    Assert.Equal("he-IL", req.Locale);
                    var batch = Interlocked.Increment(ref polls) switch
                    {
                        1 => new DialogBatch([], new SysdDialog(10, "com.example.cam", "מצלמה", @"C:\i.png", Camera)),
                        2 => new DialogBatch([], new SysdDialog(11, "com.example.app", "Example", string.Empty, new DialogBody.Crash(77, 0xC0000005, string.Empty))),
                        3 => new DialogBatch([], new SysdDialog(12, "com.example.app", "Example", string.Empty, new DialogBody.Unknown(99))),
                        4 => new DialogBatch([11], null),
                        _ => null,
                    };
                    if (batch is null)
                    {
                        Thread.Sleep(20);
                        batch = new DialogBatch([], null);
                    }

                    return TestWire.Encode(new SysdResponse.Dialogs(batch), id);
                case SysdWire.Kind.DialogShown:
                    lock (reports)
                    {
                        reports.Add(req);
                    }

                    return TestWire.Encode(new SysdResponse.DialogShownNoted(), id);
                case SysdWire.Kind.FinishDialog:
                    lock (reports)
                    {
                        reports.Add(req);
                    }

                    return TestWire.Encode(new SysdResponse.DialogFinished(), id);
                default:
                    return FakeSysd.Answer(id, req, []);
            }
        });
        using var waiter = sysd.Client();
        using var reporter = sysd.Client();
        var shown = new RecordingDialogs();
        var pump = new DialogPump(waiter, reporter, shown, Strings, "he-IL", TimeSpan.FromMilliseconds(10), waitMs: 50);
        using var cts = new CancellationTokenSource();
        var run = pump.RunAsync(() => true, cts.Token);

        await Until(() => shown.Closed.Count == 1);
        var (perm, prompt) = Assert.Single(shown.Permissions);
        Assert.Equal("PermissionAskCamera:\u2068מצלמה\u2069", prompt.Question);
        Assert.Equal([DialogChoice.Allow, DialogChoice.AllowOnce, DialogChoice.Deny], prompt.Buttons.Select(b => b.Choice));
        var (crash, report) = Assert.Single(shown.Crashes);
        Assert.Equal(("CrashTitle:Example", "CrashReasonAccessViolation", 77u), (report.Title, report.Explanation, report.Pid));
        Assert.Equal([11ul], shown.Closed);
        Assert.True(crash.IsFinished);
        Assert.Equal(1, pump.OpenCount);

        perm.ReportShown();
        perm.ReportShown();
        perm.Finish(DialogChoice.AllowOnce);
        perm.Finish(DialogChoice.Deny);

        // A cancelled dialog reports nothing when its window closes afterwards.
        crash.Finish(DialogChoice.CrashClose);
        await Until(() => pump.OpenCount == 0);
        await pump.ReportsDone;
        cts.Cancel();
        Assert.Equal(EventPumpEnd.Cancelled, await run);

        lock (reports)
        {
            Assert.Equal(
                [(SysdWire.Kind.FinishDialog, 12ul, DialogChoice.Dismissed), (SysdWire.Kind.DialogShown, 10ul, (ushort)0), (SysdWire.Kind.FinishDialog, 10ul, DialogChoice.AllowOnce)],
                reports.Select(r => (r.Kind, r.DialogId, r.Choice)));
        }
    }

    /// <summary>
    /// An app that ended itself at once is explained, with sysd's account
    /// kept for the report, and nothing calls it a crash (ADR 0190).
    /// </summary>
    [Fact]
    public void AnAppThatClosedItself_IsNotCalledACrash()
    {
        const string account = "the app closed itself (exit status 3) 1.2 s after it started, before it showed anything. It reported no error.";
        var r = NotificationBridge.Explain("com.example.app", "Example", 77, 3, account, DateTimeOffset.UnixEpoch, Strings, closed: true);
        Assert.Equal(("ClosedTitle:Example", "ClosedExplanation", account, true), (r.Title, r.Explanation, r.Reason, r.Closed));
        Assert.Equal("exit_code", ReportPayloadBuilder.CrashReason(3, account, closed: true));
        Assert.Equal("exit_code", ReportPayloadBuilder.CrashReason(0xE0A00009, account, closed: true));
    }

    /// <summary>
    /// An app that was not started: plain words, and sysd's reason only in
    /// the report.
    /// </summary>
    [Fact]
    public void AnAppThatWasNotStarted_IsExplainedWithoutTheInternalReason()
    {
        const string reason = "the app was not started: the package cannot be read";
        var r = NotificationBridge.Explain("com.example.app", "Example", 77, 1, reason, DateTimeOffset.UnixEpoch, Strings, closed: true, notOpened: true);
        Assert.Equal(("NotOpenedTitle:Example", "NotOpenedExplanation", reason, true), (r.Title, r.Explanation, r.Reason, r.Closed));
    }

    /// <summary>
    /// File pickers: the pump shows the Windows file dialog's prompt, reports
    /// the chosen paths with FinishPicker and a closed picker as dismissed,
    /// and closes a picker sysd cancelled.
    /// </summary>
    [Fact]
    public async Task FilePickers_ReportPaths_OrDismissal()
    {
        var reports = new List<SysdRequest>();
        var polls = 0;
        var open = new DialogBody.FilePicker(PickerMode.Open, ["image/*"], ["*.png", "*.jpg"], true, string.Empty, @"C:\Users\u\Pictures");
        var create = new DialogBody.FilePicker(PickerMode.Create, ["text/plain"], ["*.txt"], false, "notes.txt", string.Empty);
        var tree = new DialogBody.FilePicker(PickerMode.OpenTree, [], [], false, string.Empty, string.Empty);
        await using var sysd = new FakeSysd((id, req) =>
        {
            switch (req.Kind)
            {
                case SysdWire.Kind.WaitDialog:
                    var batch = Interlocked.Increment(ref polls) switch
                    {
                        1 => new DialogBatch([], new SysdDialog(20, "com.example.notes", "פתקים", string.Empty, open)),
                        2 => new DialogBatch([], new SysdDialog(21, "com.example.notes", "פתקים", string.Empty, create)),
                        3 => new DialogBatch([], new SysdDialog(22, "com.example.notes", "פתקים", string.Empty, tree)),
                        4 => new DialogBatch([22], null),
                        _ => null,
                    };
                    if (batch is null)
                    {
                        Thread.Sleep(20);
                        batch = new DialogBatch([], null);
                    }

                    return TestWire.Encode(new SysdResponse.Dialogs(batch), id);
                case SysdWire.Kind.DialogShown:
                    return TestWire.Encode(new SysdResponse.DialogShownNoted(), id);
                case SysdWire.Kind.FinishDialog or SysdWire.Kind.FinishPicker:
                    lock (reports)
                    {
                        reports.Add(req);
                    }

                    return TestWire.Encode(new SysdResponse.DialogFinished(), id);
                default:
                    return FakeSysd.Answer(id, req, []);
            }
        });
        using var waiter = sysd.Client();
        using var reporter = sysd.Client();
        var shown = new RecordingDialogs();
        var pump = new DialogPump(waiter, reporter, shown, Strings, "he-IL", TimeSpan.FromMilliseconds(10), waitMs: 50);
        using var cts = new CancellationTokenSource();
        var run = pump.RunAsync(() => true, cts.Token);

        await Until(() => shown.Closed.Count == 1);
        Assert.Equal(3, shown.Pickers.Count);
        var (s1, p1) = shown.Pickers[0];
        Assert.Equal(PickerMode.Open, p1.Mode);
        Assert.Equal("PickerTitleOpenMany:\u2068פתקים\u2069", p1.Title);
        Assert.Equal("PickerTypeImages", p1.FilterName);
        Assert.Equal("*.png;*.jpg", p1.FilterSpec);
        Assert.True(p1.Multiple);
        Assert.Null(p1.DefaultExtension);
        var (s2, p2) = shown.Pickers[1];
        Assert.Equal(("PickerTitleCreate:\u2068פתקים\u2069", "PickerButtonSave", "notes.txt", "txt"), (p2.Title, p2.OkLabel, p2.SuggestedName, p2.DefaultExtension));
        var (s3, p3) = shown.Pickers[2];
        Assert.Equal(("PickerButtonTree", "PickerTypeAll", "*.*"), (p3.OkLabel, p3.FilterName, p3.FilterSpec));
        Assert.Equal([22ul], shown.Closed);

        s1.FinishPicked([@"C:\Users\u\Pictures\a.png", @"C:\Users\u\Pictures\ב.jpg"]);
        s1.FinishPicked([@"C:\other"]);
        s2.FinishPicked(null);
        // Cancelled: nothing is reported when the dialog then closes.
        s3.FinishPicked([@"C:\x"]);
        await Until(() => pump.OpenCount == 0);
        await pump.ReportsDone;
        cts.Cancel();
        await run;

        lock (reports)
        {
            Assert.Equal(2, reports.Count);
            Assert.Equal((SysdWire.Kind.FinishPicker, 20ul), (reports[0].Kind, reports[0].DialogId));
            Assert.Equal([@"C:\Users\u\Pictures\a.png", @"C:\Users\u\Pictures\ב.jpg"], reports[0].Paths!);
            Assert.Equal((SysdWire.Kind.FinishDialog, 21ul, DialogChoice.Dismissed), (reports[1].Kind, reports[1].DialogId, reports[1].Choice));
        }
    }

    [Fact]
    public async Task AnOldSysd_EndsThePump_AsUnsupported()

    {
        await using var sysd = FakeSysd.Running();
        using var waiter = sysd.Client();
        using var reporter = sysd.Client();
        var pump = new DialogPump(waiter, reporter, new RecordingDialogs(), Strings, "en-US", TimeSpan.FromMilliseconds(10), waitMs: 50);

        Assert.Equal(EventPumpEnd.Unsupported, await pump.RunAsync(() => true, CancellationToken.None));
    }

    [Fact]
    public async Task WithoutSysd_TheBackgroundPumpStops()
    {
        using var waiter = new SysdClient("andruna-test-none-" + Guid.NewGuid().ToString("N"), TimeSpan.FromMilliseconds(50));
        var pump = new DialogPump(waiter, waiter, new RecordingDialogs(), Strings, "en-US", TimeSpan.FromMilliseconds(10));

        Assert.Equal(EventPumpEnd.ServiceGone, await pump.RunAsync(() => false, CancellationToken.None));
    }
}

public class PermissionPromptTests
{
    private static readonly KeyStrings Strings = new();

    private static SysdDialog Dialog(string group, bool oneTime, params string[] permissions) =>
        new(1, "com.example.app", "Example", @"C:\x\icon.png", new DialogBody.Permission(group, permissions, oneTime));

    [Theory]
    [InlineData("android.permission-group.CAMERA", "PermissionAskCamera")]
    [InlineData("android.permission-group.MICROPHONE", "PermissionAskMicrophone")]
    [InlineData("android.permission-group.LOCATION", "PermissionAskLocation")]
    [InlineData("android.permission-group.CONTACTS", "PermissionAskContacts")]
    [InlineData("android.permission-group.NOTIFICATIONS", "PermissionAskNotifications")]
    [InlineData("android.permission-group.READ_MEDIA_VISUAL", "PermissionAskPhotos")]
    [InlineData("android.permission-group.NEARBY_DEVICES", "PermissionAskNearbyDevices")]
    public void KnownGroups_HaveTheirOwnQuestion(string group, string key)
    {
        var p = PermissionPrompt.For(Dialog(group, false, "android.permission.X"), Strings);
        Assert.Equal(key + ":\u2068Example\u2069", p.Question);
        Assert.Empty(p.Details);
        Assert.Equal(("PermissionWindowTitle", "Example", "com.example.app", @"C:\x\icon.png"), (p.WindowTitle, p.Label, p.Package, p.IconPngPath));
    }

    [Fact]
    public void BackgroundLocation_IsAQuestionOfItsOwnAndSaysAllTheTime()
    {
        const string group = "android.permission-group.BACKGROUND_LOCATION";
        var p = PermissionPrompt.For(Dialog(group, false, "android.permission.ACCESS_BACKGROUND_LOCATION"), Strings);
        Assert.Equal("PermissionAskBackgroundLocation:\u2068Example\u2069", p.Question);
        Assert.Equal(["PermissionBackgroundLocationDetail"], p.Details);
        Assert.Equal(["PermissionAllTheTime", "PermissionDeny"], p.Buttons.Select(b => b.Text));
        Assert.Equal([DialogChoice.Allow, DialogChoice.Deny], p.Buttons.Select(b => b.Choice));
        Assert.Empty(p.LocationNote);

        // Its switch is not the location's.
        var toggles = Permissions.Toggles([new(group, PermissionState.Off), new("android.permission-group.LOCATION", PermissionState.On)], Strings);
        Assert.Equal([("Perm_ACCESS_BACKGROUND_LOCATION", false), ("PermGroupLocation", true)], toggles.Select(t => (t.Description, t.IsOn)));
        Assert.False(Permissions.IsToggled("android.permission.ACCESS_BACKGROUND_LOCATION", [toggles[1]]));
        Assert.True(Permissions.IsToggled("android.permission.ACCESS_BACKGROUND_LOCATION", [toggles[0]]));
    }

    [Fact]
    public void LocalNetwork_SaysWhatItIsAndThatTheAppMayNeedToStartAgain()
    {
        var p = PermissionPrompt.For(Dialog("android.permission-group.LOCAL_NETWORK", false, "android.permission.ACCESS_LOCAL_NETWORK"), Strings);
        Assert.Equal("PermissionAskLocalNetwork:\u2068Example\u2069", p.Question);
        Assert.Equal(["PermissionLocalNetworkDetail"], p.Details);
        Assert.Equal([DialogChoice.Allow, DialogChoice.Deny], p.Buttons.Select(b => b.Choice));
    }

    [Fact]
    public void CameraSource_AsksWhetherToUseTheCameraOrAnImage()
    {
        var d = new SysdDialog(4, "com.example.bank", "Bank", @"C:\x\icon.png", new DialogBody.CameraSource("Integrated Camera"));
        var p = PermissionPrompt.ForCameraSource(d, Strings);
        Assert.Equal("CameraSourceAsk:\u2068Bank\u2069", p.Question);
        Assert.Equal("CameraSourceWindowTitle", p.WindowTitle);
        Assert.Empty(p.Details);
        Assert.False(p.OffersManualLocation);
        Assert.Equal(
            [new PromptButton("CameraSourceUseCamera", DialogChoice.CameraUse), new PromptButton("CameraSourceChooseImage", DialogChoice.CameraChooseImage), new PromptButton("CameraSourceCancel", DialogChoice.Dismissed)],
            p.Buttons);
    }

    private static ChooserPrompt Chooser(string title, bool always, params ChooserTarget[] targets) => ChooserPrompt.For(
        new SysdDialog(4, "com.example.bank", "Bank", string.Empty, new DialogBody.Chooser(title, targets, always)), Strings);

    private static readonly ChooserTarget Mail = new("com.example.mail", "Compose", "Mail", "New message", @"C:\x\icon.png");

    private static readonly ChooserTarget Outlook = new(string.Empty, "WindowsHandler", "Outlook", string.Empty, string.Empty);

    [Fact]
    public void Chooser_AnswersWithTheNumberOfTheApp()
    {
        var p = Chooser("Share a word", false, Mail, Outlook);
        Assert.Equal(("ChooserWindowTitle", "Share a word", false), (p.WindowTitle, p.Heading, p.OfferAlways));
        Assert.Equal(
            [new ChooserEntry("Mail", "New message", @"C:\x\icon.png", 1, true), new ChooserEntry("Outlook", "ChooserWindowsApp", string.Empty, 2, false)],
            p.Entries);
        Assert.Equal((ushort)1, p.Answer(p.Entries[0], false));
    }

    [Fact]
    public void Chooser_Always_GoesWithAppsOnly()
    {
        var p = Chooser(" ", true, Mail, Outlook);
        Assert.Equal("ChooserOpenWith", p.Heading);
        Assert.True(p.OfferAlways);
        Assert.Equal((ushort)0x8001, p.Answer(p.Entries[0], true));
        Assert.Null(p.Answer(p.Entries[1], true));
        Assert.Equal((ushort)2, p.Answer(p.Entries[1], false));
        Assert.False(Chooser(string.Empty, true, Outlook).OfferAlways);
    }

    [Fact]
    public void Accounts_AnswerWithTheirNumber()
    {
        var p = AccountPrompt.For(
            new SysdDialog(4, "com.example.mail", "Mail", string.Empty, new DialogBody.Accounts(["a@example.org", "b@example.org"], [string.Empty, "Notes"])), Strings);
        Assert.Contains("Mail", p.Heading, StringComparison.Ordinal);
        Assert.False(p.OfferAlways);
        Assert.Equal(["a@example.org", "b@example.org"], p.Entries.Select(e => e.Text));
        Assert.Equal([(ushort?)1, (ushort?)2], p.Entries.Select(e => p.Answer(e, false)));
        Assert.Equal(["AccountGoogle", "Notes"], p.Entries.Select(e => e.Detail));
        Assert.DoesNotContain("example", new DialogBody.Accounts(["a@example.org"], [string.Empty]).ToString(), StringComparison.Ordinal);
    }

    [Theory]
    [InlineData(1, true, "WifiJoinHeadingOne", "WifiJoinLeaves")]
    [InlineData(1, false, "WifiJoinHeadingOne", "WifiJoinStays")]
    [InlineData(3, true, "WifiJoinHeadingMany", "WifiJoinLeaves")]
    public void WifiJoin_NamesTheAppTheNetworksAndWhatStops(int count, bool leaves, string heading, string message)
    {
        WifiJoinNetwork[] all = [new("Lamp-1", false, 3), new("Lamp-2", true, 1), new(" ", true, WifiJoinNetwork.NotHeard)];
        var body = new DialogBody.WifiJoin(all[..count], leaves);
        var p = WifiJoinPrompt.For(new SysdDialog(4, "org.example.lamp", "Lamp", string.Empty, body), Strings);
        Assert.StartsWith(heading, p.Heading, StringComparison.Ordinal);
        Assert.Contains("Lamp", p.Heading, StringComparison.Ordinal);
        Assert.Equal(count == 1, p.Heading.Contains("Lamp-1", StringComparison.Ordinal));
        Assert.Equal(message, p.Message);
        Assert.False(p.OfferAlways);
        Assert.Equal(new[] { "Lamp-1", "Lamp-2", "WifiJoinHiddenName" }[..count], p.Entries.Select(e => e.Text));
        Assert.Equal(new[] { "WifiJoinOpen", "WifiJoinSecured", "WifiJoinNotHeard" }[..count], p.Entries.Select(e => e.Detail));
        Assert.Equal(new ushort?[] { 1, 2, 3 }[..count], p.Entries.Select(e => p.Answer(e, false)));
        Assert.DoesNotContain("Lamp", body.ToString(), StringComparison.Ordinal);
    }

    [Fact]
    public void AccessToAnAccount_NamesTheAppTheAccountAndItsApp()
    {
        var body = new DialogBody.AccountAccess("dana", "Notes");
        var p = AccountPrompt.ForAccess(new SysdDialog(4, "com.example.tasks", "Tasks", string.Empty, body), Strings);
        Assert.Equal("AccountAccessAsk:\u2068Tasks\u2069|\u2068Notes\u2069", p.Question);
        Assert.Equal(["AccountAccessDetail:\u2068dana\u2069|\u2068Notes\u2069"], p.Details);
        Assert.Equal([DialogChoice.Allow, DialogChoice.Deny], p.Buttons.Select(b => b.Choice));
        Assert.False(p.OffersManualLocation);
        Assert.DoesNotContain("dana", body.ToString(), StringComparison.Ordinal);
    }

    [Theory]
    [InlineData(MediaAction.Write, "MediaAskWrite", false)]
    [InlineData(MediaAction.Trash, "MediaAskTrash", false)]
    [InlineData(MediaAction.Untrash, "MediaAskUntrash", false)]
    [InlineData(MediaAction.Favorite, "MediaAskFavorite", false)]
    [InlineData(MediaAction.Unfavorite, "MediaAskUnfavorite", false)]
    [InlineData(MediaAction.Delete, "MediaAskDelete", true)]
    public void MediaRequest_NamesTheAppAndTheFiles(MediaAction action, string key, bool deletes)
    {
        PermissionPrompt Ask(uint count, params string[] names) => MediaRequestPrompt.For(
            new SysdDialog(4, "com.example.gallery", "Gallery", string.Empty, new DialogBody.MediaRequest(action, count, names)), Strings);
        string[] last = deletes ? ["MediaDeleteDetail"] : [];

        var one = Ask(1, "a.jpg");
        Assert.Equal(key + "One:\u2068Gallery\u2069", one.Question);
        Assert.Equal(["\u2068a.jpg\u2069", .. last], one.Details);
        Assert.Equal([DialogChoice.Allow, DialogChoice.Deny], one.Buttons.Select(b => b.Choice));

        var many = Ask(12, "1", "2", "3", "4", "5", "6");
        Assert.Equal(key + ":\u2068Gallery\u2069|12", many.Question);
        Assert.Equal(["\u20681\u2069", "\u20682\u2069", "\u20683\u2069", "\u20684\u2069", "\u20685\u2069", "MediaMoreFiles:7", .. last], many.Details);
        Assert.DoesNotContain("a.jpg", new DialogBody.MediaRequest(action, 1, ["a.jpg"]).ToString(), StringComparison.Ordinal);
    }

    [Fact]
    public void FrameImage_NamesTheApp()
    {
        var p = FrameImagePrompt.For(new SysdDialog(4, "com.example.bank", "Bank", string.Empty, new DialogBody.FrameImage(@"C:\framing\1.jpg", 1920, 1080)), Strings);
        Assert.Contains("Bank", p.Heading, StringComparison.Ordinal);
        Assert.Equal((1920u, 1080u), (p.Width, p.Height));
    }

    [Fact]
    public void Framing_StartsWithTheWholeImage()
    {
        var f = new ImageFraming(400, 200, 100, 100);
        Assert.Equal("0 0 0 65536 65536", f.Answer());
        Assert.Equal(new FramePart(0, 0.25, 1, 0.5), f.Image);

        // Nothing to move, and nothing smaller than the whole image.
        f.Move(0.3, 0.3);
        f.ZoomTo(0.2);
        f.ZoomTo(double.NaN);
        Assert.Equal("0 0 0 65536 65536", f.Answer());
    }

    [Fact]
    public void Framing_GivesWhatTheFrameShows()
    {
        // At 2 the height fills the frame, and half of the width does.
        var f = new ImageFraming(400, 200, 100, 100);
        f.ZoomTo(2);
        Assert.Equal("0 16384 0 32768 65536", f.Answer());
        f.Move(5, 5);
        Assert.Equal("0 0 0 32768 65536", f.Answer());
        f.Move(-5, 0);
        Assert.Equal("0 32768 0 32768 65536", f.Answer());

        // Turned, its right end is at the bottom.
        f.Turn();
        Assert.Equal("1 0 32768 65536 32768", f.Answer());
        f.Turn();
        f.Turn();
        f.Turn();
        Assert.Equal("0 32768 0 32768 65536", f.Answer());
    }

    [Fact]
    public void Framing_ZoomsAboutThePointer()
    {
        var f = new ImageFraming(100, 100, 0, 0);
        f.ZoomTo(2, 0, 0);
        Assert.Equal("0 0 0 32768 32768", f.Answer());
        f.ZoomTo(4, 1, 1);
        Assert.Equal("0 16384 16384 16384 16384", f.Answer());
        f.ZoomTo(1000);
        Assert.Equal(ImageFraming.MaxZoom, f.Zoom);
    }

    [Fact]
    public void Framing_WithoutAShapeHasTheImages()
    {
        var f = new ImageFraming(400, 200, 0, 0);
        Assert.Equal(2, f.Shape);
        f.Turn();
        Assert.Equal(0.5, f.Shape);
        Assert.Equal("1 0 0 65536 65536", f.Answer());
    }

    [Fact]
    public void TakePicture_NamesTheApp()
    {
        var p = TakePicturePrompt.For(
            new SysdDialog(4, "com.example.chat", "Chat", string.Empty, new DialogBody.TakePicture(@"C:\captures\1", false)), Strings);
        Assert.Contains("Chat", p.Heading, StringComparison.Ordinal);
        Assert.False(p.OfferImage);
        Assert.Equal(@"C:\captures\1", p.Folder);
    }

    [Fact]
    public void TakePicture_WithTheMostPixels()
    {
        CameraFormat[] formats = [new(640, 480, 30), new(1920, 1080, 5), new(1280, 720, 15), new(1280, 720, 30)];
        Assert.Equal(3, TakePicturePrompt.Best(formats, live: true));
        Assert.Equal(1, TakePicturePrompt.Best(formats, live: false));
        Assert.Equal(0, TakePicturePrompt.Best([new(1920, 1080, 5)], live: true));
        Assert.Equal(-1, TakePicturePrompt.Best([], live: true));
    }

    [Fact]
    public void Chooser_OffersTheCameraBesideFiles()
    {
        var p = Chooser(string.Empty, false,
            new ChooserTarget(string.Empty, "com.android.camera.CameraActivity", "Camera", string.Empty, string.Empty),
            new ChooserTarget(string.Empty, "com.android.documentsui.picker.PickActivity", "Files", string.Empty, string.Empty));
        Assert.Equal(["Camera", "Files"], p.Entries.Select(e => e.Text));
        Assert.All(p.Entries, e => Assert.Empty(e.Detail));
        Assert.Equal(2, p.Entries.Select(e => e.Glyph).Distinct().Count());
    }

    [Fact]
    public void Chooser_WithoutApps_SaysSo()
    {
        var p = Chooser("Share", false);
        Assert.Empty(p.Entries);
        Assert.Equal("ChooserNoApps", p.Heading);
    }

    [Fact]
    public void OneTime_OffersWhileUsing_OnlyThisTime_AndDeny()
    {
        var p = PermissionPrompt.For(Dialog("android.permission-group.CAMERA", true, "android.permission.CAMERA"), Strings);
        Assert.Equal(
            [new PromptButton("PermissionWhileUsing", DialogChoice.Allow), new PromptButton("PermissionOnlyThisTime", DialogChoice.AllowOnce), new PromptButton("PermissionDeny", DialogChoice.Deny)],
            p.Buttons);
    }

    [Fact]
    public void WithoutOneTime_OffersAllowAndDeny()
    {
        var p = PermissionPrompt.For(Dialog("android.permission-group.CONTACTS", false, "android.permission.READ_CONTACTS"), Strings);
        Assert.Equal([new PromptButton("PermissionAllow", DialogChoice.Allow), new PromptButton("PermissionDeny", DialogChoice.Deny)], p.Buttons);
    }

    [Fact]
    public void UnknownGroup_AsksGenerally_AndListsWhatThePermissionsDo()
    {
        var p = PermissionPrompt.For(Dialog("org.example.group.THINGS", false, "android.permission.READ_CONTACTS", "org.example.permission.THING"), Strings);
        Assert.Equal("PermissionAskOther:\u2068Example\u2069", p.Question);
        Assert.Equal(["Perm_READ_CONTACTS", "PermOther"], p.Details);
    }

    [Fact]
    public void APermissionAnotherAppDeclares_IsNamed()
    {
        const string Read = "org.example.owner.permission.READ";
        var p = PermissionPrompt.For(Dialog(Read, false, Read), Strings);
        Assert.Equal("PermissionAskDeclared:\u2068Example\u2069", p.Question);
        Assert.Equal(["\u2068" + Read + "\u2069"], p.Details);
        Assert.Equal([new PromptButton("PermissionAllow", DialogChoice.Allow), new PromptButton("PermissionDeny", DialogChoice.Deny)], p.Buttons);
    }

    [Fact]
    public void AllFilesAccess_AsksForTheAppsFolders_WithAllowAndDeny()
    {
        var p = PermissionPrompt.For(Dialog(PermissionPrompt.AllFilesAccess, false, PermissionPrompt.AllFilesAccess), Strings);
        Assert.Equal("PermissionAskAllFiles:⁨Example⁩", p.Question);
        Assert.Equal(["PermissionAllFilesDetail:⁨Example⁩"], p.Details);
        Assert.Equal([new PromptButton("PermissionAllow", DialogChoice.Allow), new PromptButton("PermissionDeny", DialogChoice.Deny)], p.Buttons);
    }

    [Theory]
    [InlineData(PermissionPrompt.Overlay, "PermissionAskOverlay", "PermissionOverlayDetail:\u2068Example\u2069")]
    [InlineData(PermissionPrompt.WriteSettings, "PermissionAskWriteSettings", "PermissionWriteSettingsDetail")]
    public void ASpecialAccess_SaysWhatItCovers(string permission, string question, string detail)
    {
        var p = PermissionPrompt.For(Dialog(permission, false, permission), Strings);
        Assert.Equal(question + ":\u2068Example\u2069", p.Question);
        Assert.Equal([detail], p.Details);
        Assert.Equal([DialogChoice.Allow, DialogChoice.Deny], p.Buttons.Select(b => b.Choice));
    }

    [Fact]
    public void ALabelessApp_IsNamedByItsPackage()
    {
        var p = PermissionPrompt.For(Dialog("android.permission-group.CAMERA", true) with { Label = " " }, Strings);
        Assert.Equal("PermissionAskCamera:\u2068com.example.app\u2069", p.Question);
    }
}
