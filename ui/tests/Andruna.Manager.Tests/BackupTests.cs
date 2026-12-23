using System.Collections.Concurrent;
using System.Runtime.CompilerServices;
using System.Text;
using System.Text.RegularExpressions;
using System.Xml.Linq;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Tests;

/// <summary>
/// Saving and restoring an app's data in the manager (ADR 0263): the codec
/// against the payloads the Rust encoder writes to
/// crates/andruna-ipc/tests/golden/v1-backup.txt, the password's rules, the
/// progress, cancel and every end. The passwords are made up.
/// </summary>
public sealed partial class BackupTests
{
    private const string Package = "com.example.app";
    private const string Chosen = "C:\\Users\\u\\Documents\\גיבוי.andbackup";
    private const string Password = "made-up סוד";
    private const ulong Job = 0x0102030405060708;
    private static readonly KeyStrings Strings = new();

    private static readonly Dictionary<string, (uint Id, byte[] Payload)> Golden = File.ReadAllLines(RepoFile("crates", "andruna-ipc", "tests", "golden", "v1-backup.txt"))
        .Where(l => l.Length > 0 && !l.StartsWith('#'))
        .Select(l => l.Split(' '))
        .ToDictionary(f => f[0], f => (uint.Parse(f[1]), Convert.FromHexString(f[2])));

    private static string RepoFile(params string[] parts) => Path.Combine([RepoDir(), .. parts]);

    private static string RepoDir([CallerFilePath] string here = "") =>
        Path.GetFullPath(Path.Combine(Path.GetDirectoryName(here)!, "..", "..", ".."));

    private static byte[] Utf8(string s) => Encoding.UTF8.GetBytes(s);

    private static BackupProgress P(uint seq, BackupStage stage, ulong done, ulong total, bool cancellable = true) =>
        new(seq, stage, done, total, cancellable);

    private static Dictionary<string, SysdRequest> Requests => new()
    {
        ["request.check"] = SysdRequest.CheckBackup(Package),
        ["request.save"] = SysdRequest.SaveAppData(Package, Chosen, Utf8(Password)),
        ["request.restore"] = SysdRequest.RestoreAppData(Package, Chosen, Utf8(Password)),
        ["request.wait"] = SysdRequest.WaitBackup(Job, 3, 5000),
        ["request.cancel"] = SysdRequest.CancelBackup(Job),
    };

    private static Dictionary<string, SysdResponse> Responses
    {
        get
        {
            SysdResponse Restored(BackupKeys keys, uint missing) => new SysdResponse.AppDataRestored(12, 5_000_000_000, keys, missing);
            var all = new Dictionary<string, SysdResponse>
            {
                ["response.possible"] = new SysdResponse.BackupPossible(),
                ["response.begun"] = new SysdResponse.BackupBegun(Job),
                ["response.progress"] = new SysdResponse.BackupProgressed(P(4, BackupStage.Copying, 5_000_000_000, 7_000_000_000)),
                ["response.progress_finishing"] = new SysdResponse.BackupProgressed(P(4, BackupStage.Finishing, 5_000_000_000, 7_000_000_000, false)),
                ["response.saved"] = new SysdResponse.AppDataSaved(12, 5_000_000_000, 5_001_000_000, 1),
                ["response.restored"] = Restored(BackupKeys.Present, 0),
                ["response.restored_no_keys"] = Restored(BackupKeys.None, 0),
                ["response.restored_missing_keys"] = Restored(BackupKeys.Missing, 2),
                ["response.restored_unknown_keys"] = Restored(BackupKeys.Unknown, 0),
                ["response.cancel_noted"] = new SysdResponse.BackupCancelNoted(true),
            };
            for (var c = SysdErrorCode.BackupNotAllowed; c <= SysdErrorCode.AppDataNotSettled; c++)
            {
                all[$"response.error_{(ushort)c}"] = new SysdResponse.Error(c, "detail");
            }

            return all;
        }
    }

    [Fact]
    public void Codec_MatchesTheRustGoldenFile()
    {
        Assert.Equal(Golden.Keys.Order(), Requests.Keys.Concat(Responses.Keys).Order());
        foreach (var (name, request) in Requests)
        {
            var (id, payload) = Golden[name];
            Assert.Equal(Convert.ToHexString(payload), Convert.ToHexString(SysdWire.EncodeRequest(request, id)));
        }

        foreach (var (name, response) in Responses)
        {
            var (id, payload) = Golden[name];
            Assert.Equal((id, response), SysdWire.DecodeResponse(payload));
        }
    }

    [Fact]
    public void EveryErrorCode_HasItsOwnText_InBothLanguages()
    {
        var english = Resources("en-US");
        for (var c = SysdErrorCode.BackupNotAllowed; c <= SysdErrorCode.AppDataNotSettled; c++)
        {
            Assert.True(c.IsKnown());
            Assert.True(english.ContainsKey(ServiceMessages.ForError(c, Strings)), c.ToString());
        }

        // Keys chosen by a condition, which the general test does not see.
        foreach (var file in new[]
                 {
                     RepoFile("ui", "src", "Andruna.Manager.Core", "ViewModels", "BackupViewModel.cs"),
                     RepoFile("ui", "src", "Andruna.Manager", "Pages", "BackupDialog.cs"),
                 })
        {
            foreach (Match m in Literal().Matches(File.ReadAllText(file)))
            {
                Assert.True(english.ContainsKey(m.Groups[1].Value), m.Groups[1].Value);
            }
        }
    }

    [GeneratedRegex(@"""((?:App(?:Backup|Restore)|Picker|SysdError)[A-Za-z]+)""")]
    private static partial Regex Literal();

    private static Dictionary<string, string> Resources(string language) =>
        XDocument.Load(RepoFile("ui", "src", "Andruna.Manager", "Strings", language, "Resources.resw")).Root!.Elements("data")
            .ToDictionary(e => (string)e.Attribute("name")!, e => (string)e.Element("value")!);

    private static BackupViewModel Vm(FakeSysd sysd, bool restore, string title = "Example") =>
        new(Package, title, new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings, restore) { WaitMs = 50 };

    /// <summary>A sysd that begins the job, reports <paramref name="reports"/> one by one and ends it with <paramref name="end"/>.</summary>
    private static FakeSysd Scripted(SysdResponse end, ConcurrentQueue<SysdRequest>? seen = null, params BackupProgress[] reports)
    {
        var next = 0;
        return new FakeSysd((id, req) =>
        {
            seen?.Enqueue(req);
            return TestWire.Encode(req.Kind switch
            {
                SysdWire.Kind.CheckBackup => new SysdResponse.BackupPossible(),
                SysdWire.Kind.SaveAppData or SysdWire.Kind.RestoreAppData => new SysdResponse.BackupBegun(Job),
                SysdWire.Kind.WaitBackup => next < reports.Length ? new SysdResponse.BackupProgressed(reports[next++]) : end,
                SysdWire.Kind.CancelBackup => new SysdResponse.BackupCancelNoted(true),
                _ => new SysdResponse.Error(SysdErrorCode.UnknownRequest, string.Empty),
            }, id);
        });
    }

    [Fact]
    public async Task Save_ShowsTheProgress_AndSaysWhereTheFileIs()
    {
        var seen = new ConcurrentQueue<SysdRequest>();
        await using var sysd = Scripted(
            new SysdResponse.AppDataSaved(3, 3000, 4000, 0),
            seen,
            P(1, BackupStage.Preparing, 0, 0),
            P(2, BackupStage.Copying, 1000, 4000),
            P(3, BackupStage.Finishing, 4000, 4000, false));
        var vm = Vm(sysd, restore: false);
        var shown = new List<(string Text, double? Fraction, bool CanCancel)>();
        vm.PropertyChanged += (_, e) =>
        {
            if (e.PropertyName == nameof(vm.CanCancel))
            {
                shown.Add((vm.ProgressText, vm.ProgressFraction, vm.CanCancel));
            }
        };

        Assert.Null(await vm.CheckAsync());
        // The letters in another form of Unicode: the file has one.
        var end = await vm.RunAsync(Chosen, "cafe\u0301 au lait");

        Assert.Equal(("AppBackupDoneTitle", "AppBackupDoneMessage:Example|גיבוי.andbackup|4 KB"), (end!.Title, end.Message));
        Assert.True(vm.Succeeded);
        Assert.False(vm.CanCancel);
        Assert.Equal(
            [
                ("AppBackupPreparing", null, true),
                ("AppBackupPreparing", null, true),
                ("AppBackupCopying:1 KB|4 KB", 0.25, true),
                ("AppBackupFinishing", null, false),
                ("AppBackupFinishing", null, false),
            ],
            shown);
        var save = Assert.Single(seen, r => r.Kind == SysdWire.Kind.SaveAppData);
        Assert.Equal((Package, Chosen, "caf\u00e9 au lait"), (save.Package, save.Backup!.Path, Encoding.UTF8.GetString(save.Backup.Password)));
        Assert.Equal([0u, 1, 2, 3], seen.Where(r => r.Kind == SysdWire.Kind.WaitBackup).Select(r => r.Sequence));
        Assert.DoesNotContain("caf", end.ToString() + save + save.Backup, StringComparison.Ordinal);
    }

    [Theory]
    [InlineData(BackupKeys.None, "")]
    [InlineData(BackupKeys.Present, "")]
    [InlineData(BackupKeys.Missing, " AppRestoreDoneKeysMissing")]
    [InlineData(BackupKeys.Unknown, " AppRestoreDoneKeysUnknown")]
    [InlineData((BackupKeys)9, " AppRestoreDoneKeysUnknown")]
    public async Task Restore_SaysWhatBecameOfTheKeys(BackupKeys keys, string added)
    {
        await using var sysd = Scripted(new SysdResponse.AppDataRestored(3, 3000, keys, 2));

        var end = await Vm(sysd, restore: true).RunAsync(Chosen, "x");

        Assert.Equal(("AppRestoreDoneTitle", "AppRestoreDoneMessage:Example" + added), (end!.Title, end.Message));
    }

    [Fact]
    public async Task Errors_SayWhy_AndThatNothingChanged()
    {
        await using (var sysd = Scripted(new SysdResponse.Error(SysdErrorCode.BackupDamaged, "detail")))
        {
            var vm = Vm(sysd, restore: true);
            var end = await vm.RunAsync(Chosen, "x");
            Assert.Equal(("AppRestoreFailedTitle", "SysdErrorBackupDamaged AppRestoreNothingChanged"), (end!.Title, end.Message));
            Assert.False(vm.Succeeded || vm.WasWrongPassword);
        }

        // The data is aside until sysd can put it back: not "kept".
        await using (var sysd = Scripted(new SysdResponse.Error(SysdErrorCode.AppDataNotSettled, "detail")))
        {
            Assert.Equal("SysdErrorAppDataNotSettled", (await Vm(sysd, restore: true).RunAsync(Chosen, "x"))!.Message);
        }

        await using (var sysd = Scripted(new SysdResponse.Error(SysdErrorCode.WrongPassword, string.Empty)))
        {
            var vm = Vm(sysd, restore: true);
            Assert.NotNull(await vm.RunAsync(Chosen, "x"));
            Assert.True(vm.WasWrongPassword);
        }

        await using (var sysd = Scripted(new SysdResponse.Error(SysdErrorCode.NoSpace, string.Empty)))
        {
            var end = await Vm(sysd, restore: false).RunAsync(Chosen, "0123456789");
            Assert.Equal(("AppBackupFailedTitle", "SysdErrorNoSpace"), (end!.Title, end.Message));
        }

        // The app's choice, and a sysd without the requests: before a file is
        // chosen.
        await using (var sysd = new FakeSysd((id, _) => TestWire.Encode(new SysdResponse.Error(SysdErrorCode.BackupNotAllowed, string.Empty), id)))
        {
            Assert.Equal("SysdErrorBackupNotAllowed", (await Vm(sysd, restore: false).CheckAsync())!.Message);
        }

        await using (var sysd = FakeSysd.Running(Package))
        {
            Assert.Equal("AppBackupUnavailable", (await Vm(sysd, restore: false).CheckAsync())!.Message);
        }
    }

    /// <summary>sysd went away while it worked: how it ended is not known, and the text does not pretend.</summary>
    [Theory]
    [InlineData(true, "AppRestoreLost")]
    [InlineData(false, "AppBackupLost")]
    public async Task LostConnection_IsNotCalledAFailure(bool restore, string text)
    {
        await using var sysd = new FakeSysd((id, req) => req.Kind is SysdWire.Kind.WaitBackup
            ? null
            : TestWire.Encode(new SysdResponse.BackupBegun(Job), id));

        Assert.Equal(text, (await Vm(sysd, restore).RunAsync(Chosen, "0123456789"))!.Message);
    }

    [Fact]
    public async Task Cancel_IsSentToTheJob_AndEndsWithoutAMessage()
    {
        var cancelled = new TaskCompletionSource<ulong>();
        uint seq = 0;
        await using var sysd = new FakeSysd((id, req) => TestWire.Encode(req.Kind switch
        {
            SysdWire.Kind.SaveAppData => new SysdResponse.BackupBegun(Job),
            SysdWire.Kind.WaitBackup when cancelled.Task.IsCompleted => new SysdResponse.Error(SysdErrorCode.Cancelled, string.Empty),
            SysdWire.Kind.WaitBackup => new SysdResponse.BackupProgressed(P(++seq, BackupStage.Copying, 1, 100)),
            _ => Noted(req.BackupJob),
        }, id));
        SysdResponse Noted(ulong job)
        {
            cancelled.TrySetResult(job);
            return new SysdResponse.BackupCancelNoted(true);
        }

        var vm = Vm(sysd, restore: false);
        var run = vm.RunAsync(Chosen, "0123456789");
        await vm.CancelAsync();
        Assert.False(vm.CanCancel);

        Assert.Null(await run);
        Assert.Equal(Job, await cancelled.Task);
        Assert.False(vm.Succeeded);
    }

    [Fact]
    public async Task Passwords_AreLongEnough_AndTypedTwice()
    {
        await using var sysd = FakeSysd.Running();
        var save = Vm(sysd, restore: false);
        Assert.Equal("AppBackupPasswordShort:10", save.PasswordProblem(string.Empty, string.Empty));
        Assert.Equal("AppBackupPasswordShort:10", save.PasswordProblem("ninechars", "ninechars"));
        // As sysd counts: characters, not UTF-16 units; half a character is none.
        Assert.Equal("AppBackupPasswordShort:10", save.PasswordProblem("😀😀😀😀😀", "😀😀😀😀😀"));
        Assert.Equal("AppBackupPasswordShort:10", save.PasswordProblem("0123456789\ud83d", "0123456789\ud83d"));
        Assert.Equal("AppBackupPasswordDiffers", save.PasswordProblem("0123456789", "0123456780"));
        Assert.Null(save.PasswordProblem("0123456789", "0123456789"));

        // A file opens with the password it has.
        var restore = Vm(sysd, restore: true);
        Assert.Equal("AppBackupPasswordEmpty", restore.PasswordProblem(string.Empty, string.Empty));
        Assert.Null(restore.PasswordProblem("x", string.Empty));
    }

    [Theory]
    [InlineData("Example", "Example 2026-12-23.andbackup")]
    [InlineData("הבנק שלי", "הבנק שלי 2026-12-23.andbackup")]
    [InlineData("a/b\\c:d*?\u202egpj ", "a b c d gpj 2026-12-23.andbackup")]
    [InlineData("...", "com.example.app 2026-12-23.andbackup")]
    public async Task FileName_IsTheAppsName_AndTheDay(string title, string want)
    {
        await using var sysd = FakeSysd.Running();
        Assert.Equal(want, Vm(sysd, restore: false, title).SuggestedFileName(new DateTime(2026, 12, 23)));
    }

    [Fact]
    public async Task Page_TurnsTheDataButtonsOff_WhileItWorks()
    {
        await using var sysd = FakeSysd.Running(Package);
        var vm = new AppPageViewModel(Package, new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings, TestServices.AppPage());
        await vm.LoadAsync();
        Assert.True(vm.CanClearData);
        var second = false;

        await vm.BackUpAsync(async () =>
        {
            Assert.False(vm.CanClearData);
            await vm.BackUpAsync(() =>
            {
                second = true;
                return Task.FromResult<UserMessage?>(null);
            });
            return new UserMessage("t", "m");
        });

        Assert.False(second);
        Assert.True(vm.CanClearData);
        Assert.Equal(new UserMessage("t", "m"), vm.Notice);
        // Cancelled: the page says nothing new.
        await vm.BackUpAsync(() => Task.FromResult<UserMessage?>(null));
        Assert.Equal(new UserMessage("t", "m"), vm.Notice);
    }
}
