using Andruna.Manager.Core.Dialogs;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Tests;

/// <summary>
/// An app's request to install, update or uninstall another app (ADR 0211)
/// as the manager words it, and the "install other apps" special access
/// (the codec is in <see cref="DialogGoldenTests"/>).
/// </summary>
public sealed class InstallRequestTests
{
    private static readonly KeyStrings Strings = new();
    private const string Store = "org.example.store";
    private const string Camera = "android.permission.CAMERA";
    private const string Internet = "android.permission.INTERNET";

    private static SysdDialog Dialog(DialogBody body, string label = "Store") =>
        new(7, Store, label, @"C:\store.png", body);

    private static DialogBody.Install Install(string installedName = "", ulong installedCode = 0, string[]? newPermissions = null) => new(
        "org.example.notes", "Notes", @"C:\notes.png", "2.1", 21, installedName, installedCode,
        [Internet, Camera, "org.example.notes.permission.C2D_MESSAGE"], newPermissions ?? []);

    [Fact]
    public void ANewApp_IsInstalledOrCancelled()
    {
        var p = InstallRequestPrompt.For(Dialog(Install()), Strings);
        Assert.Equal("InstallRequestWindowTitle", p.WindowTitle);
        Assert.Equal("InstallRequestAsk:Store|Notes", p.Question);
        Assert.Equal(("Store", @"C:\store.png", "Notes", @"C:\notes.png"), (p.RequesterLabel, p.RequesterIconPngPath, p.AppLabel, p.AppIconPngPath));
        Assert.Equal("InstallRequestVersion:2.1", p.VersionLine);
        Assert.Equal("InstallRequestPermissions", p.PermissionsHeader);
        // Readable names, sensitive first; the app's own permission is left out; nothing is new.
        Assert.Equal(
            [new InstallPermissionLine(Camera, "Perm_CAMERA", false), new InstallPermissionLine(Internet, "Perm_INTERNET", false)],
            p.Permissions);
        Assert.Equal("InstallRequestNote", p.Note);
        Assert.Equal(
            [new PromptButton("InstallRequestInstall", DialogChoice.Install), new PromptButton("InstallRequestCancel", DialogChoice.Dismissed)],
            p.Buttons);
        Assert.False(p.IsUninstall);
    }

    [Fact]
    public void AnUpdate_ShowsBothVersions_AndMarksNewPermissions()
    {
        var p = InstallRequestPrompt.For(Dialog(Install("2.0", 20, [Camera])), Strings);
        Assert.Equal("InstallRequestUpdateWindowTitle", p.WindowTitle);
        Assert.Equal("InstallRequestAskUpdate:Store|Notes", p.Question);
        Assert.Equal("InstallRequestVersionUpdate:2.0|2.1", p.VersionLine);
        Assert.Equal("InstallRequestUpdateNote", p.Note);
        Assert.Equal([true, false], p.Permissions.Select(l => l.IsNew));
        Assert.Equal(Camera, p.Permissions[0].Name);
        Assert.Equal("InstallRequestUpdate", p.Buttons[0].Text);
        Assert.Equal(DialogChoice.Install, p.Buttons[0].Choice);

        // Without version names the codes are shown; without a label, the package.
        var codes = InstallRequestPrompt.For(
            Dialog(Install() with { VersionName = string.Empty, InstalledVersionCode = 3, Label = string.Empty }, label: string.Empty), Strings);
        Assert.Equal("InstallRequestVersionUpdate:3|21", codes.VersionLine);
        Assert.Equal($"InstallRequestAskUpdate:{Store}|org.example.notes", codes.Question);
    }

    [Fact]
    public void NewerKeptData_IsNamed_AndGoesOnlyByItsOwnAnswer()
    {
        var p = InstallRequestPrompt.For(Dialog(Install() with { NewerDataVersionCode = 30, NewerDataVersionName = "3.0" }), Strings);
        Assert.Equal("InstallNewerDataMessage:\u20663.0\u2069|\u20662.1\u2069", p.Note);
        Assert.Equal(
            [new PromptButton("InstallRequestCancel", DialogChoice.Dismissed), new PromptButton("InstallActionDeleteData", DialogChoice.InstallDeletingData)],
            p.Buttons);

        // Versions of one name are told apart by their codes.
        var same = InstallRequestPrompt.For(Dialog(Install() with { NewerDataVersionCode = 30, NewerDataVersionName = "2.1" }), Strings);
        Assert.Equal("InstallNewerDataMessage:\u206630\u2069|\u206621\u2069", same.Note);
    }

    [Fact]
    public void SeveralApps_AreEachNamed_WithTheirVersionsAndPermissions()
    {
        var extra = Install() with { Package = "org.example.b", Label = "Extra", VersionName = "1", Permissions = [] };
        var p = InstallRequestPrompt.For(Dialog(new DialogBody.InstallSet([Install("2.0", 20, [Camera]), extra])), Strings);
        Assert.Equal("InstallRequestSetWindowTitle", p.WindowTitle);
        Assert.Equal("InstallRequestAskSet:Store", p.Question);
        Assert.Equal("InstallRequestSetNote", p.Note);
        Assert.Equal(string.Empty, p.AppLabel);
        Assert.Equal(["Notes", "Extra"], p.Apps.Select(a => a.AppLabel));
        Assert.Equal(["InstallRequestVersionUpdate:2.0|2.1", "InstallRequestVersion:1"], p.Apps.Select(a => a.VersionLine));
        Assert.Equal((Camera, true), (p.Apps[0].Permissions[0].Name, p.Apps[0].Permissions[0].IsNew));
        Assert.Empty(p.Apps[1].Permissions);
        Assert.Equal([DialogChoice.Install, DialogChoice.Dismissed], p.Buttons.Select(b => b.Choice));
    }

    [Fact]
    public void AnAppWithoutPermissions_SaysSo()
    {
        var p = InstallRequestPrompt.For(Dialog(Install() with { Permissions = [] }), Strings);
        Assert.Empty(p.Permissions);
        Assert.Equal("InstallRequestNoPermissions", p.PermissionsHeader);
    }

    [Fact]
    public void AnUninstall_IsUninstalledOrCancelled()
    {
        var p = InstallRequestPrompt.For(Dialog(new DialogBody.Uninstall("org.example.notes", "Notes", string.Empty)), Strings);
        Assert.True(p.IsUninstall);
        Assert.Equal("UninstallRequestWindowTitle", p.WindowTitle);
        Assert.Equal("UninstallRequestAsk:Store|Notes", p.Question);
        Assert.Equal("UninstallRequestNote", p.Note);
        Assert.Empty(p.Permissions);
        Assert.Equal(
            [new PromptButton("UninstallRequestUninstall", DialogChoice.Uninstall), new PromptButton("InstallRequestCancel", DialogChoice.Dismissed)],
            p.Buttons);
    }

    [Fact]
    public void AFailedInstall_SaysWhy_AndIsOnlyClosed()
    {
        var p = InstallRequestPrompt.For(Dialog(new DialogBody.InstallFailed("org.example.notes", "Notes", @"C:\notes.png", 5)), Strings);
        Assert.Equal("InstallFailedWindowTitle", p.WindowTitle);
        Assert.Equal("InstallFailedApp:Notes", p.Question);
        Assert.Equal(("Notes", @"C:\notes.png"), (p.AppLabel, p.AppIconPngPath));
        Assert.Equal("InstallFailedConflict", p.Note);
        Assert.Empty(p.Permissions);
        Assert.Equal(string.Empty, p.PermissionsHeader);
        Assert.Equal([new PromptButton("InstallFailedOk", DialogChoice.Dismissed)], p.Buttons);

        // An APK that was not read: no app, the requester is named.
        var unread = InstallRequestPrompt.For(Dialog(new DialogBody.InstallFailed(string.Empty, string.Empty, string.Empty, 4)), Strings);
        Assert.Equal("InstallFailedFrom:Store", unread.Question);
        Assert.Equal(string.Empty, unread.AppLabel);
        Assert.Equal("InstallFailedInvalid", unread.Note);

        // Each public failure status has its reason; others are general.
        Assert.Equal(
            ["InstallFailedBlocked", "InstallFailedStorage", "InstallFailedIncompatible", "InstallFailedOther", "InstallFailedOther"],
            new[] { 2, 6, 7, 1, 8 }.Select(s => InstallRequestPrompt.For(Dialog(new DialogBody.InstallFailed("a.b", "B", string.Empty, s)), Strings).Note));
    }

    [Fact]
    public void InstallingOtherApps_IsASpecialAccess()
    {
        var dialog = Dialog(new DialogBody.Permission(PermissionPrompt.InstallApps, [PermissionPrompt.InstallApps], false));
        var p = PermissionPrompt.For(dialog, Strings);
        Assert.Equal("PermissionAskInstallApps:\u2068Store\u2069", p.Question);
        Assert.Equal(["PermissionInstallAppsDetail"], p.Details);
        Assert.Equal([DialogChoice.Allow, DialogChoice.Deny], p.Buttons.Select(b => b.Choice));

        // The switch on the app's page.
        var toggles = Permissions.Toggles([new PermissionSetting(PermissionPrompt.InstallApps, PermissionState.Off)], Strings);
        Assert.Equal([new PermissionToggle(PermissionPrompt.InstallApps, "Perm_REQUEST_INSTALL_PACKAGES", string.Empty, false)], toggles);
        Assert.True(Permissions.IsToggled(PermissionPrompt.InstallApps, toggles));
    }

    [Fact]
    public async Task ThePump_ShowsBothRequests_AndReportsTheChoices()
    {
        var finished = new List<(ulong Id, ushort Choice)>();
        var polls = 0;
        await using var sysd = new FakeSysd((id, req) =>
        {
            switch (req.Kind)
            {
                case SysdWire.Kind.WaitDialog:
                    var batch = Interlocked.Increment(ref polls) switch
                    {
                        1 => new DialogBatch([], new SysdDialog(20, Store, "Store", string.Empty, Install())),
                        2 => new DialogBatch([], new SysdDialog(21, Store, "Store", string.Empty, new DialogBody.Uninstall("org.example.notes", "Notes", string.Empty))),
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
                case SysdWire.Kind.FinishDialog:
                    lock (finished)
                    {
                        finished.Add((req.DialogId, req.Choice));
                    }

                    return TestWire.Encode(new SysdResponse.DialogFinished(), id);
                default:
                    return FakeSysd.Answer(id, req, []);
            }
        });
        using var waiter = sysd.Client();
        using var reporter = sysd.Client();
        var shown = new RecordingDialogs();
        var pump = new DialogPump(waiter, reporter, shown, Strings, "en-US", TimeSpan.FromMilliseconds(10), waitMs: 50);
        using var cts = new CancellationTokenSource();
        var run = pump.RunAsync(() => true, cts.Token);

        var start = DateTime.UtcNow;
        while (shown.Installs.Count < 2)
        {
            Assert.True(DateTime.UtcNow - start < TimeSpan.FromSeconds(10), "timed out");
            await Task.Delay(10);
        }

        Assert.False(shown.Installs[0].Prompt.IsUninstall);
        Assert.True(shown.Installs[1].Prompt.IsUninstall);
        shown.Installs[0].Session.Finish(DialogChoice.Install);
        // Closing the window after the answer changes nothing.
        shown.Installs[0].Session.Finish(DialogChoice.Dismissed);
        shown.Installs[1].Session.Finish(DialogChoice.Dismissed);
        await pump.ReportsDone;
        cts.Cancel();
        await run;
        Assert.Equal([(20ul, DialogChoice.Install), (21ul, DialogChoice.Dismissed)], finished);
    }
}