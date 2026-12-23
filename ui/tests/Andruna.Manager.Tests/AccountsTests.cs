using System.Runtime.CompilerServices;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Tests;

/// <summary>
/// The accounts page (ADR 0245): the codec against the payloads the Rust
/// encoder writes to crates/andruna-ipc/tests/golden/v1-accounts.txt, and
/// the page's list, removal and "remove access" against a sysd in the test.
/// </summary>
public sealed class AccountsTests
{
    private static readonly KeyStrings Strings = new();
    private static readonly UserAccount Dana = new("dana", "org.example.account");
    private static readonly UserAccount Mine = new("user@example.org", UserAccount.Google);

    private static readonly Dictionary<string, (uint Id, byte[] Payload)> Golden = File.ReadAllLines(FixturePath())
        .Where(l => l.Length > 0 && !l.StartsWith('#'))
        .Select(l => l.Split(' '))
        .ToDictionary(f => f[0], f => (uint.Parse(f[1]), Convert.FromHexString(f[2])));

    private static string FixturePath([CallerFilePath] string here = "") => Path.GetFullPath(Path.Combine(
        Path.GetDirectoryName(here)!, "..", "..", "..", "crates", "andruna-ipc", "tests", "golden", "v1-accounts.txt"));

    private static AccountApp App(string package, string label) => new(package, label, $@"C:\x\{package}\icon.png");

    private static readonly AccountApp Notes = App("org.example.notes", "\u05e4\u05ea\u05e7");

    private static List<AccountEntry> Several() =>
    [
        new(Dana, Notes, []),
        new(Mine, Notes, [App("org.example.tasks", "Tasks"), App("org.example.mail", "Mail")]),
    ];

    private static Dictionary<string, SysdRequest> Requests => new()
    {
        ["request.list"] = SysdRequest.ListAccounts("he-IL"),
        ["request.remove"] = SysdRequest.RemoveAccount(Dana),
        ["request.hide"] = SysdRequest.HideAccount(Dana, "org.example.tasks"),
    };

    private static Dictionary<string, SysdResponse> Responses => new()
    {
        ["response.list_empty"] = new SysdResponse.Accounts([]),
        ["response.list"] = new SysdResponse.Accounts(Several()),
        ["response.changed"] = new SysdResponse.AccountsChanged(),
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
    public void Codec_RefusesCutAnswers()
    {
        var payload = Golden["response.list"].Payload;
        Assert.Throws<SysdProtocolException>(() => SysdWire.DecodeResponse(payload[..^1]));
        Assert.Throws<SysdProtocolException>(() => SysdWire.DecodeResponse([.. payload, 0]));
    }

    [Fact]
    public void Texts_DoNotSayTheAccountsNames()
    {
        object[] values = [Dana, Mine, .. Requests.Values, .. Several()];
        foreach (var text in values.Select(v => v.ToString()!))
        {
            Assert.DoesNotContain("dana", text, StringComparison.Ordinal);
            Assert.DoesNotContain("user@", text, StringComparison.Ordinal);
        }
    }

    /// <summary>A client over these accounts that keeps what it is asked.</summary>
    private sealed class Client(List<AccountEntry> accounts) : IAccountClient
    {
        public List<string> Asked { get; } = [];

        public SysdErrorCode? Refuse { get; set; }

        /// <summary>A change waits for it.</summary>
        public TaskCompletionSource? Hold { get; set; }

        private SysdResult<T>? Refused<T>() => Refuse is { } code ? SysdResult<T>.Fail(SysdOutcome.ServiceError, "refused", code) : null;

        public Task<SysdResult<IReadOnlyList<AccountEntry>>> ListAccountsAsync(string locale, CancellationToken ct = default) =>
            Task.FromResult(Refused<IReadOnlyList<AccountEntry>>() ?? SysdResult<IReadOnlyList<AccountEntry>>.Ok([.. accounts]));

        public async Task<SysdResult<bool>> RemoveAccountAsync(UserAccount account, CancellationToken ct = default)
        {
            Asked.Add($"remove {account.Name} {account.Type}");
            await (Hold?.Task ?? Task.CompletedTask);
            return Refused<bool>() ?? SysdResult<bool>.Ok(accounts.RemoveAll(a => a.Account == account) > 0);
        }

        public Task<SysdResult<bool>> HideAccountAsync(UserAccount account, string package, CancellationToken ct = default)
        {
            Asked.Add($"hide {account.Name} {package}");
            if (Refused<bool>() is { } r)
            {
                return Task.FromResult(r);
            }

            var i = accounts.FindIndex(a => a.Account == account);
            accounts[i] = accounts[i] with { SeenBy = accounts[i].SeenBy.Where(a => a.Package != package).ToList() };
            return Task.FromResult(SysdResult<bool>.Ok(true));
        }
    }

    private static async Task<AccountsViewModel> Load(Client client)
    {
        var vm = new AccountsViewModel(client, Strings, "en-US", () => true);
        Assert.False(vm.IsEmpty);
        await vm.LoadAsync();
        return vm;
    }

    [Fact]
    public async Task NoAccount_SaysSo()
    {
        var vm = await Load(new Client([]));
        Assert.True(vm.IsEmpty);
        Assert.False(vm.HasNotice);
    }

    [Fact]
    public async Task Accounts_AreListedWithTheirAppAndWhoSeesThem()
    {
        var pad = Notes with { Label = "Pad" };
        var accounts = Several();
        accounts[0] = accounts[0] with { App = pad };
        accounts.Add(new(new("avi", "org.example.chat"), new("org.example.chat", string.Empty, string.Empty), []));
        accounts.Add(new(new("avi", Dana.Type), pad, []));
        var vm = await Load(new Client(accounts));

        Assert.False(vm.IsEmpty);
        Assert.Equal(
            ["user@example.org AccountGoogle", "avi org.example.chat", "avi Pad", "dana Pad"],
            vm.Accounts.Select(a => $"{a.Name} {a.AppLabel}"));
        Assert.Equal(["Mail", "Tasks"], vm.Accounts[0].SeenBy.Select(a => a.Label));
        Assert.True(vm.Accounts[0].HasViewers);
        Assert.False(vm.Accounts[3].HasViewers);
        Assert.Equal("AccountsRemoveGoogleMessage:\u2068user@example.org\u2069", vm.RemovalText(vm.Accounts[0]));
        Assert.Equal("AccountsRemoveMessage:\u2068dana\u2069|\u2068Pad\u2069", vm.RemovalText(vm.Accounts[3]));
    }

    [Fact]
    public async Task Removing_AsksOnceForThatAccountOnly()
    {
        var client = new Client(Several()) { Hold = new() };
        var vm = await Load(client);
        var row = vm.Accounts.Single(a => a.Name == "dana");
        var first = vm.RemoveAsync(row);
        await vm.RemoveAsync(row);
        client.Hold.SetResult();
        await first;

        Assert.Equal(["remove dana org.example.account"], client.Asked);
        Assert.Equal(["user@example.org"], vm.Accounts.Select(a => a.Name));
    }

    [Fact]
    public async Task RemovingAccess_IsOfThatAppOnly()
    {
        var client = new Client(Several());
        var vm = await Load(client);
        await vm.HideAsync(vm.Accounts[0].SeenBy[1]);

        Assert.Equal(["hide user@example.org org.example.tasks"], client.Asked);
        Assert.Equal(["Mail"], vm.Accounts[0].SeenBy.Select(a => a.Label));
    }

    [Fact]
    public async Task AFailure_IsSaidAndWhatIsShownStays()
    {
        var client = new Client(Several());
        var vm = await Load(client);
        client.Refuse = SysdErrorCode.Internal;
        await vm.RemoveAsync(vm.Accounts[0]);
        Assert.Equal("AccountsFailedTitle", vm.Notice?.Title);
        Assert.Equal(2, vm.Accounts.Count);
        Assert.False(vm.IsEmpty);

        client.Refuse = null;
        await vm.LoadAsync();
        Assert.False(vm.HasNotice);

        // A list that could not be read is not an empty one.
        var none = await Load(new Client([]) { Refuse = SysdErrorCode.Internal });
        Assert.True(none.HasNotice);
        Assert.False(none.IsEmpty);
    }
}
