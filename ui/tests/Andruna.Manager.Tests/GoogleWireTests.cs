using System.Runtime.CompilerServices;
using Andruna.Manager.Core.Sysd;

namespace Andruna.Manager.Tests;

/// <summary>
/// The manager's codec for the Google account messages (0x0080..=0x0085,
/// 0x8080) against the golden payloads the Rust encoder writes to
/// crates/andruna-ipc/tests/golden/v1-google.txt (ADR 0181). The lines are
/// kept here as well, so the codec is checked before that file reaches
/// main; once it is there, it must hold the same lines.
/// </summary>
public class GoogleWireTests
{
    /// <summary>The lines of v1-google.txt, without its comments.</summary>
    private static readonly string[] GoldenLines =
    [
        "request.get_google_account 30 010080001e000000",
        "request.begin_google_sign_in 31 010081001f000000",
        "request.cancel_google_sign_in 32 0100820020000000",
        "request.google_sign_out 33 0100830021000000",
        "request.wait_google_account 34 01008400220000000700000030750000",
        "request.set_google_tier 35 010085002300000000",
        "response.google_account 34 010080802200000008000000010001100075736572406578616d706c652e6f72670400000089504e470000",
        "response.google_account_running 31 010080801f000000020000000001000000000000000000",
        "response.google_account_failed 32 0100808020000000030000000000030000000000002300746865207369676e2d696e207061676520636f756c64206e6f742062652073686f776e",
    ];

    private static string FixturePath([CallerFilePath] string here = "") => Path.GetFullPath(Path.Combine(
        Path.GetDirectoryName(here)!, "..", "..", "..", "crates", "andruna-ipc", "tests", "golden", "v1-google.txt"));

    private static readonly Dictionary<string, (uint Id, byte[] Payload)> Golden = GoldenLines
        .Select(l => l.Split(' '))
        .ToDictionary(f => f[0], f => (uint.Parse(f[1]), Convert.FromHexString(f[2])));

    public static TheoryData<string, SysdRequest> Requests => new()
    {
        { "request.get_google_account", SysdRequest.GetGoogleAccount },
        { "request.begin_google_sign_in", SysdRequest.BeginGoogleSignIn },
        { "request.cancel_google_sign_in", SysdRequest.CancelGoogleSignIn },
        { "request.google_sign_out", SysdRequest.GoogleSignOut },
        { "request.wait_google_account", SysdRequest.WaitGoogleAccount(7, 30_000) },
        { "request.set_google_tier", SysdRequest.SetGoogleTier(GoogleTier.None) },
    };

    public static TheoryData<string, SysdResponse> Responses => new()
    {
        {
            "response.google_account", new SysdResponse.GoogleAccount(new GoogleAccountState(
                8, GoogleTier.MicroG, GoogleSignInState.Idle, GoogleSignInOutcome.SignedIn, "user@example.org", new PngImage([0x89, 0x50, 0x4E, 0x47]), string.Empty))
        },
        {
            "response.google_account_running", new SysdResponse.GoogleAccount(new GoogleAccountState(
                2, GoogleTier.None, GoogleSignInState.Running, GoogleSignInOutcome.None, string.Empty, null, string.Empty))
        },
        {
            "response.google_account_failed", new SysdResponse.GoogleAccount(new GoogleAccountState(
                3, GoogleTier.None, GoogleSignInState.Idle, GoogleSignInOutcome.Failed, string.Empty, null, "the sign-in page could not be shown"))
        },
    };

    [Fact]
    public void Lines_CoverEveryMessage()
    {
        var names = Requests.Select(r => (string)r[0]).Concat(Responses.Select(r => (string)r[0]));
        Assert.Equal(Golden.Keys.Order(), names.Order());
    }

    [Fact]
    public void Lines_AreTheRustGoldenFile_WhenItIsHere()
    {
        // The Rust side (crates/andruna-ipc) lands in its own change; from then
        // on the file and these lines must not differ.
        var path = FixturePath();
        if (!File.Exists(path))
        {
            return;
        }

        var lines = File.ReadAllLines(path).Where(l => l.Length > 0 && !l.StartsWith('#')).ToArray();
        Assert.Equal(GoldenLines, lines);
    }

    [Theory]
    [MemberData(nameof(Requests))]
    public void Requests_EncodeToTheGoldenBytes(string name, SysdRequest request)
    {
        var (id, payload) = Golden[name];

        Assert.Equal(Convert.ToHexString(payload), Convert.ToHexString(SysdWire.EncodeRequest(request, id)));

        // The test server reads them back as sent.
        var (gotId, decoded) = TestWire.DecodeRequest(payload);
        Assert.Equal(id, gotId);
        Assert.Equal(request.Kind, decoded.Kind);
        Assert.Equal(request.Sequence, decoded.Sequence);
        Assert.Equal(request.TimeoutMs, decoded.TimeoutMs);
    }

    [Theory]
    [MemberData(nameof(Responses))]
    public void Responses_DecodeFromTheGoldenBytes(string name, SysdResponse expected)
    {
        var (id, payload) = Golden[name];

        var (gotId, response) = SysdWire.DecodeResponse(payload);

        Assert.Equal(id, gotId);
        Assert.Equal(expected, response);

        // The test server's encoder produces the same bytes, so FakeSysd speaks the real protocol.
        Assert.Equal(Convert.ToHexString(payload), Convert.ToHexString(TestWire.Encode(expected, id)));
    }

    [Fact]
    public void Decoder_RejectsEveryTruncation_AndTrailingBytes()
    {
        foreach (var (_, payload) in Golden.Where(g => g.Key.StartsWith("response.")).Select(g => g.Value))
        {
            for (var cut = 0; cut < payload.Length; cut++)
            {
                Assert.Throws<SysdProtocolException>(() => SysdWire.DecodeResponse(payload.AsSpan(0, cut)));
            }

            Assert.Throws<SysdProtocolException>(() => SysdWire.DecodeResponse([.. payload, 0]));
        }
    }

    [Fact]
    public void Decoder_RejectsAPictureLongerThanTheMessage()
    {
        var payload = Golden["response.google_account"].Payload.ToArray();

        // The picture's length (after header, seq, three bytes, the address) says 0xFFFFFFFF.
        var at = SysdWire.HeaderLength + 4 + 3 + 2 + "user@example.org".Length;
        payload.AsSpan(at, 4).Fill(0xFF);

        Assert.Throws<SysdProtocolException>(() => SysdWire.DecodeResponse(payload));
    }

    [Fact]
    public void Wait_IsCappedAtTheLongestWaitSysdAccepts()
    {
        Assert.Equal(30_000u, IGoogleAccountClient.MaxWaitMs);
    }

    [Fact]
    public async Task Client_SendsEveryRequest_AndReadsTheAnswer()
    {
        var seen = new List<SysdRequest>();
        await using var sysd = new FakeSysd((id, req) =>
        {
            lock (seen)
            {
                seen.Add(req);
            }

            return TestWire.Encode(new SysdResponse.GoogleAccount(new GoogleAccountState(
                5, GoogleTier.MicroG, GoogleSignInState.Idle, GoogleSignInOutcome.SignedIn, "user@example.org", null, string.Empty)), id);
        });
        using var client = sysd.Client();

        var results = new[]
        {
            await client.GetGoogleAccountAsync(),
            await client.BeginGoogleSignInAsync(),
            await client.CancelGoogleSignInAsync(),
            await client.GoogleSignOutAsync(),
            await client.WaitGoogleAccountAsync(4, 90_000),
        };

        Assert.All(results, r => Assert.Equal("user@example.org", r.Value!.Email));
        Assert.Equal(
            new ushort[] { SysdWire.Kind.GetGoogleAccount,SysdWire.Kind.BeginGoogleSignIn, SysdWire.Kind.CancelGoogleSignIn, SysdWire.Kind.GoogleSignOut, SysdWire.Kind.WaitGoogleAccount },
            seen.Select(r => r.Kind));
        Assert.Equal(4u, seen[^1].Sequence);
        Assert.Equal(IGoogleAccountClient.MaxWaitMs, seen[^1].TimeoutMs);
    }

    [Fact]
    public async Task Client_ReportsAnOlderService_AsUnsupported()
    {
        await using var sysd = FakeSysd.Running();
        using var client = sysd.Client();

        var r = await client.GetGoogleAccountAsync();

        Assert.False(r.IsOk);
        Assert.True(r.IsUnsupported);
    }
}
