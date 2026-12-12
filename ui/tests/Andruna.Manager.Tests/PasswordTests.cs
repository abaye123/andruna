using System.Runtime.CompilerServices;
using Andruna.Manager.Core.Dialogs;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Tests;

/// <summary>
/// The saved passwords in the manager (ADR 0208): the codec against the
/// payloads the Rust encoder writes to
/// crates/andruna-ipc/tests/golden/v1-passwords.txt, the page, the two
/// dialogs and the uninstall offer. Every password here is made up.
/// </summary>
public sealed class PasswordTests
{
    private const string User = "user@example.org";
    private const string Secret = "made-up סוד";
    private const string Bank = "com.example.bank";
    private static readonly KeyStrings Strings = new();

    private static readonly Dictionary<string, (uint Id, byte[] Payload)> Golden = File.ReadAllLines(FixturePath())
        .Where(l => l.Length > 0 && !l.StartsWith('#'))
        .Select(l => l.Split(' '))
        .ToDictionary(f => f[0], f => (uint.Parse(f[1]), Convert.FromHexString(f[2])));

    private static string FixturePath([CallerFilePath] string here = "") => Path.GetFullPath(Path.Combine(
        Path.GetDirectoryName(here)!, "..", "..", "..", "crates", "andruna-ipc", "tests", "golden", "v1-passwords.txt"));

    private static PasswordOwner Owner(ulong id, PasswordApp app) =>
        new(id, Bank, "בנק", app == PasswordApp.Installed ? @"C:\x\icon.png" : string.Empty, app);

    private static SysdResponse DialogOf(DialogBody body) =>
        new SysdResponse.Dialogs(new DialogBatch([], new SysdDialog(12, Bank, "Bank", string.Empty, body)));

    private static Dictionary<string, SysdRequest> Requests => new()
    {
        ["request.list"] = SysdRequest.ListPasswords("he-IL"),
        ["request.set_enabled"] = SysdRequest.SetPasswordsEnabled(false),
        ["request.reveal"] = SysdRequest.RevealPassword(0x0102030405060708, 0x20034),
        ["request.copy"] = SysdRequest.CopyPassword(9, 0x20034),
        ["request.edit"] = SysdRequest.EditPassword(9, User, Secret),
        ["request.edit_user"] = SysdRequest.EditPassword(9, User, null),
        ["request.delete"] = SysdRequest.DeletePasswords([9, 10]),
        ["request.allow_saving"] = SysdRequest.AllowSavingPasswords(11),
    };

    private static Dictionary<string, SysdResponse> Responses => new()
    {
        ["response.list"] = new SysdResponse.Passwords(new PasswordList(
            true, 1,
            [new(Owner(9, PasswordApp.Installed), User, 1_795_000_000_000), new(Owner(10, PasswordApp.OtherSigner), string.Empty, 1)],
            [Owner(11, PasswordApp.NotInstalled)])),
        ["response.changed"] = new SysdResponse.PasswordsChanged(),
        ["response.revealed"] = new SysdResponse.PasswordRevealed(Secret),
        ["response.not_verified"] = new SysdResponse.PasswordNotVerified(6),
        ["response.dialogs_sign_in_offer"] = DialogOf(new DialogBody.SignInOffer(-1200, 340, 480, 112, true, [User, string.Empty])),
        ["response.dialogs_save_password"] = DialogOf(new DialogBody.SavePassword(User, true)),
    };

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
            var (gotId, got) = SysdWire.DecodeResponse(payload);
            Assert.Equal(id, gotId);
            Assert.Equal(Convert.ToHexString(payload), Convert.ToHexString(TestWire.Encode(got, id)));
            Assert.Equal(Convert.ToHexString(payload), Convert.ToHexString(TestWire.Encode(response, id)));
        }
    }

    [Fact]
    public void Codec_RefusesCutAndUnknownAnswers()
    {
        foreach (var name in new[] { "response.list", "response.revealed", "response.not_verified" })
        {
            var payload = Golden[name].Payload;
            Assert.Throws<SysdProtocolException>(() => SysdWire.DecodeResponse(payload[..^1]));
            Assert.Throws<SysdProtocolException>(() => SysdWire.DecodeResponse([.. payload, 0]));
        }
    }

    /// <summary>What a log or a report may get from these values has no user name and no password.</summary>
    [Fact]
    public void Texts_SayNeitherUserNamesNorPasswords()
    {
        var entry = new SavedSignIn(Owner(9, PasswordApp.Installed), User, 1);
        var list = new PasswordList(true, 0, [entry], []);
        var dialog = new SysdDialog(1, Bank, "Bank", string.Empty, new DialogBody.SavePassword(User, false));
        object[] values =
        [
            .. Requests.Values, .. Requests.Values.Select(r => (object?)r.Passwords ?? r), .. Responses.Values,
            entry, list, SysdResult<PasswordList>.Ok(list), new PasswordAnswer(Secret, 0),
            SysdResult<PasswordAnswer>.Ok(new PasswordAnswer(Secret, 0)), dialog, SavePasswordPrompt.For(dialog, Strings),
            new DialogBody.SignInOffer(0, 0, 1, 1, false, [User]),
        ];
        foreach (var text in values.Select(v => v.ToString()!))
        {
            Assert.DoesNotContain(User, text);
            Assert.DoesNotContain(Secret, text);
        }
    }

    /// <summary>A sysd with these sign-ins that keeps what it is asked.</summary>
    private sealed class Store
    {
        public bool Enabled { get; set; } = true;

        public byte Hello { get; set; }

        /// <summary>Windows Hello's outcome of the next verification; 0 verifies.</summary>
        public byte Outcome { get; set; }

        public List<SavedSignIn> Entries { get; } =
        [
            new(new(1, Bank, "Bank", @"C:\x\icon.png", PasswordApp.Installed), User, 5),
            new(new(2, Bank, "Bank", @"C:\x\icon.png", PasswordApp.Installed), "second", 5),
            new(new(3, "com.example.forum", "A forum", string.Empty, PasswordApp.NotInstalled), string.Empty, 5),
            new(new(4, "com.example.shop", "Shop", string.Empty, PasswordApp.OtherSigner), "third", 5),
        ];

        public List<PasswordOwner> Never { get; } = [new(7, "com.example.chat", "Chat", string.Empty, PasswordApp.Installed)];

        public List<SysdRequest> Asked { get; } = [];

        public SysdErrorCode? Refuse { get; set; }

        public byte[]? Answer(uint id, SysdRequest req)
        {
            if (req.Kind is < SysdWire.Kind.ListPasswords or > SysdWire.Kind.AllowSavingPasswords)
            {
                return null;
            }

            lock (Asked)
            {
                if (req.Kind == SysdWire.Kind.ListPasswords)
                {
                    return TestWire.Encode(new SysdResponse.Passwords(new PasswordList(Enabled, Hello, [.. Entries], [.. Never])), id);
                }

                Asked.Add(req);
                if (Refuse is { } code)
                {
                    return TestWire.Encode(new SysdResponse.Error(code, "refused"), id);
                }

                var p = req.Passwords!;
                if (req.Kind is SysdWire.Kind.RevealPassword or SysdWire.Kind.CopyPassword && Outcome != 0)
                {
                    return TestWire.Encode(new SysdResponse.PasswordNotVerified(Outcome), id);
                }

                switch (req.Kind)
                {
                    case SysdWire.Kind.RevealPassword:
                        return TestWire.Encode(new SysdResponse.PasswordRevealed(Secret), id);
                    case SysdWire.Kind.SetPasswordsEnabled:
                        Enabled = p.Enabled;
                        break;
                    case SysdWire.Kind.DeletePasswords:
                        Entries.RemoveAll(e => p.Ids.Contains(e.Owner.Id));
                        break;
                    case SysdWire.Kind.AllowSavingPasswords:
                        Never.RemoveAll(o => p.Ids.Contains(o.Id));
                        break;
                    case SysdWire.Kind.EditPassword:
                        var i = Entries.FindIndex(e => e.Owner.Id == p.Ids[0]);
                        Entries[i] = Entries[i] with { User = p.User };
                        break;
                }

                return TestWire.Encode(new SysdResponse.PasswordsChanged(), id);
            }
        }
    }

    private static FakeSysd Sysd(Store store) => new((id, req) => store.Answer(id, req) ?? FakeSysd.Answer(id, req, []));

    private static async Task<PasswordsViewModel> Page(SysdClient client)
    {
        var vm = new PasswordsViewModel(client, client, Strings, "en-US", new ServiceConnection(client, new FakeHost(true)));
        await vm.LoadAsync();
        Assert.False(vm.HasProblem);
        return vm;
    }

    [Fact]
    public async Task Page_ListsSearchesAndMarksTheEntries()
    {
        var store = new Store();
        await using var sysd = Sysd(store);
        using var client = sysd.Client();
        var vm = await Page(client);

        Assert.True(vm.IsEnabled);
        Assert.False(vm.NeedsHello);
        Assert.Equal([3ul, 2ul, 1ul, 4ul], vm.Rows.Select(r => r.Id));
        Assert.Equal(["PasswordsNotInstalled", "", "", "PasswordsOtherSigner"], vm.Rows.Select(r => r.State));
        Assert.Equal("PasswordsNoUser", vm.Rows[0].UserText);
        Assert.All(vm.Rows, r => Assert.True(r.CanReveal));
        Assert.Equal("Chat", Assert.Single(vm.Never).Label);

        vm.SearchText = " USER@ ";
        Assert.Equal([1ul], vm.Rows.Select(r => r.Id));
        vm.SearchText = "bank";
        Assert.Equal([2ul, 1ul], vm.Rows.Select(r => r.Id));
        vm.SearchText = "zzz";
        Assert.Equal("PasswordsNothingFound", vm.EmptyText);
    }

    [Fact]
    public async Task Page_WithoutHello_NeitherShowsNorCopies()
    {
        await using var sysd = Sysd(new Store { Hello = 2 });
        using var client = sysd.Client();
        var vm = await Page(client);
        Assert.True(vm.NeedsHello);
        Assert.All(vm.Rows, r => Assert.False(r.CanReveal));
    }

    [Fact]
    public async Task Page_ShowsAndCopies_OnlyWhenHelloVerified()
    {
        var store = new Store();
        await using var sysd = Sysd(store);
        using var client = sysd.Client();
        var vm = await Page(client);
        var row = vm.Rows.Single(r => r.Id == 1);

        Assert.Equal(Secret, await vm.RevealAsync(row, 0x20034));
        await vm.CopyAsync(row, 0x20034);
        Assert.Equal("PasswordsCopied", vm.Notice);
        Assert.Equal(
            [(SysdWire.Kind.RevealPassword, 1ul, 0x20034ul), (SysdWire.Kind.CopyPassword, 1ul, 0x20034ul)],
            store.Asked.Select(r => (r.Kind, r.Passwords!.Ids[0], r.Passwords.Window)));

        // Closing Windows Hello is the user's choice; a failure is said.
        store.Outcome = PasswordAnswer.Canceled;
        Assert.Null(await vm.RevealAsync(row, 0x20034));
        Assert.False(vm.HasProblem);
        store.Outcome = 5;
        await vm.CopyAsync(row, 0x20034);
        Assert.Equal("PasswordsNotVerifiedTitle", vm.Problem!.Title);
        Assert.False(vm.HasNotice);
        Assert.True(vm.CanChange);
    }

    [Fact]
    public async Task Page_EditsDeletesAllowsAndSwitches()
    {
        var store = new Store();
        await using var sysd = Sysd(store);
        using var client = sysd.Client();
        var vm = await Page(client);
        PasswordRow Row(ulong id) => vm.Rows.Single(r => r.Id == id);

        Assert.Null(await vm.EditAsync(Row(1), " new@example.org ", string.Empty));
        Assert.Equal(("new@example.org", null), (store.Asked[^1].Passwords!.User, store.Asked[^1].Passwords!.Password));
        Assert.Equal("new@example.org", Row(1).User);
        Assert.Null(await vm.EditAsync(Row(1), "new@example.org", Secret));
        Assert.Equal(Secret, store.Asked[^1].Passwords!.Password);

        store.Refuse = SysdErrorCode.InvalidChoice;
        Assert.Equal("PasswordsEditTaken", await vm.EditAsync(Row(1), "second", string.Empty));
        store.Refuse = null;

        await vm.DeleteAsync(Row(2));
        Assert.Equal("PasswordsDeleted", vm.Notice);
        Assert.DoesNotContain(vm.Rows, r => r.Id == 2);

        await vm.AllowSavingAsync(vm.Never[0]);
        Assert.False(vm.HasNever);

        await vm.SetEnabledAsync(false);
        Assert.False(vm.IsEnabled);
        Assert.Equal(3, vm.Rows.Count);

        // A refused change is said, and the switch stays where sysd has it.
        store.Refuse = SysdErrorCode.Internal;
        await vm.SetEnabledAsync(true);
        Assert.False(vm.IsEnabled);
        Assert.Equal("PasswordsFailedTitle", vm.Problem!.Title);
    }

    [Fact]
    public async Task Pump_ShowsBothDialogs_AndSendsTheAnswers()
    {
        var queue = new Queue<DialogBody>([
            new DialogBody.SignInOffer(10, 20, 300, 140, false, [User, "second"]),
            new DialogBody.SavePassword(User, false),
        ]);
        var answers = new List<(ulong, ushort)>();
        var next = 30ul;
        await using var sysd = new FakeSysd((id, req) =>
        {
            lock (answers)
            {
                switch (req.Kind)
                {
                    case SysdWire.Kind.WaitDialog:
                        var dialog = queue.TryDequeue(out var body) ? new SysdDialog(next++, Bank, "Bank", string.Empty, body) : null;
                        return TestWire.Encode(new SysdResponse.Dialogs(new DialogBatch([], dialog)), id);
                    case SysdWire.Kind.FinishDialog:
                        answers.Add((req.DialogId, req.Choice));
                        return TestWire.Encode(new SysdResponse.DialogFinished(), id);
                    default:
                        return FakeSysd.Answer(id, req, []);
                }
            }
        });
        using var waiter = sysd.Client();
        using var reporter = sysd.Client();
        var shown = new RecordingDialogs();
        var pump = new DialogPump(waiter, reporter, shown, Strings, "en-US", TimeSpan.FromMilliseconds(10), waitMs: 50);
        using var cts = new CancellationTokenSource();
        var run = pump.RunAsync(() => true, cts.Token);
        for (var i = 0; i < 1000 && shown.Saves.Count == 0; i++)
        {
            await Task.Delay(10);
        }

        var (offer, what) = Assert.Single(shown.Offers);
        Assert.Equal([User, "second"], what.Users);
        var (save, prompt) = Assert.Single(shown.Saves);
        Assert.StartsWith("SavePasswordQuestion:", prompt.Question);
        Assert.Equal(User, prompt.User);
        Assert.Equal([DialogChoice.PasswordSave, DialogChoice.Dismissed, DialogChoice.PasswordNever], prompt.Buttons.Select(b => b.Choice));

        offer.Finish(DialogChoice.SignIn(1));
        save.Finish(DialogChoice.PasswordNever);
        for (var i = 0; i < 1000 && pump.OpenCount > 0; i++)
        {
            await Task.Delay(10);
        }

        await pump.ReportsDone;
        cts.Cancel();
        await run;
        Assert.Equal([(30ul, (ushort)2), (31ul, DialogChoice.PasswordNever)], answers.Order());
    }

    [Fact]
    public async Task Uninstall_DeletesTheAppsPasswords_OnlyWhenAsked()
    {
        foreach (var delete in new[] { false, true })
        {
            var store = new Store();
            await using var sysd = TestServices.PackageSysd([TestServices.Info(Bank)], (id, req) =>
                req.Kind == SysdWire.Kind.UninstallPackage ? TestWire.Encode(new SysdResponse.Uninstalled(), id) : store.Answer(id, req));
            var vm = new AppPageViewModel(Bank, new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings, TestServices.AppPage());
            await vm.LoadAsync();

            var saved = await vm.SavedPasswordsAsync();
            Assert.Equal([1ul, 2ul], saved);
            await vm.UninstallAsync(keepData: false, delete ? saved : null);
            Assert.False(vm.IsInstalled);
            Assert.Equal(delete ? [3ul, 4ul] : [1ul, 2ul, 3ul, 4ul], store.Entries.Select(e => e.Owner.Id));
        }
    }

    /// <summary>A sysd without the messages: the uninstall dialog offers nothing, the page says so.</summary>
    [Fact]
    public async Task AnOlderSysd_HasNoPasswords()
    {
        await using var sysd = TestServices.PackageSysd([TestServices.Info(Bank)]);
        using var client = sysd.Client();
        var service = new ServiceConnection(client, new FakeHost(true));
        var app = new AppPageViewModel(Bank, service, Strings, TestServices.AppPage());
        Assert.Empty(await app.SavedPasswordsAsync());
        var page = new PasswordsViewModel(client, client, Strings, "en-US", service);
        await page.LoadAsync();
        Assert.True(page.HasProblem);
        Assert.False(page.CanChange);
    }
}
