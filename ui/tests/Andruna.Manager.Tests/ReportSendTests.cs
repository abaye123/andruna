using System.Net;
using System.Security.Authentication;
using System.Text;
using System.Text.Json;
using Andruna.Manager.Core.Diagnostics;
using Andruna.Manager.Core.Platform;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Tests;

/// <summary>Answers requests from a function, and records them. Tests only.</summary>
internal sealed class FakeHttpHandler(Func<HttpRequestMessage, CancellationToken, Task<HttpResponseMessage>> answer) : HttpMessageHandler
{
    public List<(HttpRequestMessage Request, string Body)> Requests { get; } = [];

    public static FakeHttpHandler Returning(HttpStatusCode status, string body, string mediaType = "application/json") =>
        new((_, _) => Task.FromResult(new HttpResponseMessage(status) { Content = new StringContent(body, Encoding.UTF8, mediaType) }));

    protected override async Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken cancellationToken)
    {
        var body = request.Content is null ? string.Empty : await request.Content.ReadAsStringAsync(cancellationToken);
        Requests.Add((request, body));
        return await answer(request, cancellationToken);
    }
}

public class ReportSendTests
{
    private static readonly RedactionContext Pc = new("dana", "DESKTOP-7Q2", [@"C:\Users\dana"]);
    private static readonly ReportEndpointConfig Endpoint = new(new Uri("https://reports.test/"), "k3y");

    private static ReportPayload Payload(SendKind kind = SendKind.Crash, string log = "line", bool includeLog = true, string description = "") =>
        ReportPayloadBuilder.Build(kind, kind == SendKind.Suggestion ? null : "com.example.notes", "0.1.0-alpha.2", "10.0.26100.0", "X64", "he-IL",
            description, "java.lang.IllegalStateException: no cache", 1, "java.lang.IllegalStateException: no cache", includeLog ? Log(log) : null, Pc);

    private static LogPart[] Log(string text) => [new(string.Empty, text, ReportPayloadBuilder.MaxLog)];

    [Fact]
    public void Payload_IsRedacted_Everywhere()
    {
        var p = ReportPayloadBuilder.Build(SendKind.Crash, "com.example.notes", "0.1.0", "10.0.26100.0", "X64", "en-US",
            @"It broke while dana was in C:\Users\dana\Documents, mail me at dana@example.com",
            @"crash in C:\Users\dana\AppData\x on DESKTOP-7Q2", 0xC0000005, string.Empty,
            Log("ts=1 level=info addr=192.168.1.20 v6=fe80::1c2b:3a4d:5e6f:7081%12 mac=3c:a9:f4:12:34:56 ssid=\"Cohen Home\" user=dana\nts=2 loopback=127.0.0.1 version=10.0.26100.0 time=14:02:11"), Pc);

        var all = p.ToJson();
        foreach (var secret in new[] { "dana", "DESKTOP-7Q2", "example.com", "192.168.1.20", "fe80::1c2b", "3c:a9:f4", "Cohen Home" })
        {
            Assert.DoesNotContain(secret, all, StringComparison.OrdinalIgnoreCase);
            Assert.DoesNotContain(secret, p.Preview(), StringComparison.OrdinalIgnoreCase);
        }

        Assert.Contains(@"%USERPROFILE%\Documents", p.Description, StringComparison.Ordinal);
        Assert.Contains("addr=<ip> v6=<ip> mac=<mac> ssid=<wifi> user=<user>", p.Log, StringComparison.Ordinal);
        Assert.Contains("loopback=127.0.0.1 version=10.0.26100.0 time=14:02:11", p.Log, StringComparison.Ordinal);
        Assert.Equal(("crash", "native_crash", "en"), (p.Kind, p.Reason, p.Language));
    }

    [Fact]
    public void Payload_LogKeepsItsNewestEnd_UnderTheCap()
    {
        var log = string.Join("\n", Enumerable.Range(0, 5000).Select(i => $"ts={i} level=info event=tick n={i}"));
        var p = Payload(log: log);

        Assert.True(p.Log.Length <= ReportPayloadBuilder.MaxLog);
        Assert.EndsWith("event=tick n=4999", p.Log, StringComparison.Ordinal);
        Assert.StartsWith("ts=", p.Log, StringComparison.Ordinal);
    }

    /// <summary>The crash details are redacted like everything else and stand ahead of the log, however long that is.</summary>
    [Fact]
    public void Payload_HasTheDetails_AheadOfTheLog_Redacted()
    {
        const string details = "Version: 2.5 (41)\nABI: arm64-v8a\nSplits: config.he\n\n"
            + "Uncaught exception in thread \"main\":\njava.io.IOException: C:\\Users\\dana\\x.db for dana@example.com at 192.168.1.20 on DESKTOP-7Q2\n"
            + "\tat a.B.c(B.java:1)\nCaused by: java.lang.Error: root\n\n"
            + "guest abort (signal 6) on thread 7 (main)\n#0 0x1 libc.so+0x1 build-id=ab path=C:\\Users\\dana\\AppData\\Local\\Andruna\\libc.so";
        var log = string.Join("\n", Enumerable.Range(0, 5000).Select(i => $"ts={i} level=info event=tick n={i}"));

        ReportPayload Build(bool includeLog) => ReportPayloadBuilder.Build(SendKind.Crash, "com.example.notes", "0.1.0", "10.0.26100.0", "X64", "en-US",
            string.Empty, "Exit code: 0xE0A00086\nfdsan", 0xE0A00086, "fdsan", includeLog ? Log(log) : null, Pc, details: details);

        var p = Build(true);
        Assert.StartsWith("Version: 2.5 (41)\nABI: arm64-v8a\nSplits: config.he\n", p.Log, StringComparison.Ordinal);
        Assert.Contains("Caused by: java.lang.Error: root", p.Log, StringComparison.Ordinal);
        Assert.Contains(@"path=%USERPROFILE%\AppData\Local\Andruna\libc.so", p.Log, StringComparison.Ordinal);
        Assert.EndsWith("event=tick n=4999", p.Log, StringComparison.Ordinal);
        Assert.True(p.Log.Length <= ReportPayloadBuilder.MaxLog);

        // Without the log the crash still says what it can.
        var q = Build(false);
        Assert.Equal(string.Empty, q.Log);
        Assert.Contains("Caused by: java.lang.Error: root", q.Crash, StringComparison.Ordinal);
        Assert.DoesNotContain("event=tick", q.ToJson(), StringComparison.Ordinal);

        foreach (var secret in new[] { "dana", "DESKTOP-7Q2", "example.com", "192.168.1.20" })
        {
            Assert.DoesNotContain(secret, p.ToJson() + p.Preview() + q.ToJson(), StringComparison.OrdinalIgnoreCase);
        }
    }

    [Fact]
    public void Payload_DetailsAndCrash_AreCut_AtTheirEnd()
    {
        var details = "first\n" + string.Join("\n", Enumerable.Range(0, 9000).Select(i => $"frame {i}"));
        var p = ReportPayloadBuilder.Build(SendKind.Crash, "a.b", "0.1.0", "10", "X64", "en-US",
            string.Empty, details, 1, "x", Log("the last line"), Pc, details: details);
        Assert.StartsWith("first\n", p.Log, StringComparison.Ordinal);
        Assert.Contains("... cut", p.Log, StringComparison.Ordinal);
        Assert.EndsWith("the last line", p.Log, StringComparison.Ordinal);
        Assert.StartsWith("first\n", p.Crash, StringComparison.Ordinal);
        Assert.True(p.Crash.Length <= ReportPayloadBuilder.MaxCrash && p.Log.Length <= ReportPayloadBuilder.MaxLog);
    }

    [Fact]
    public void Payload_WithoutTheLogTicked_HasNoLog()
    {
        var p = Payload(log: "ts=1 level=error secret stuff", includeLog: false);
        Assert.Equal(string.Empty, p.Log);
        Assert.DoesNotContain("secret stuff", p.ToJson(), StringComparison.Ordinal);
        Assert.DoesNotContain("Log:", p.Preview(), StringComparison.Ordinal);

        var suggestion = Payload(SendKind.Suggestion, log: "ts=1 level=error", description: "Please add a map");
        Assert.Equal((string.Empty, string.Empty, "feedback", "andruna"), (suggestion.Log, suggestion.Crash, suggestion.Path, suggestion.Reason));
    }

    [Fact]
    public void Payload_UsesTheWorkersFieldNames()
    {
        using var doc = JsonDocument.Parse(Payload().ToJson());
        var names = doc.RootElement.EnumerateObject().Select(p => p.Name).Order();
        Assert.Equal(["andruna_version", "architecture", "crash", "description", "kind", "language", "log", "package", "reason", "windows_version"], names);
    }

    [Fact]
    public void Payload_OfAFullHebrewLog_FitsTheFirstWorkersLimit()
    {
        var json = (Payload() with { Log = new string('\u05D0', ReportPayloadBuilder.MaxLog), Description = "\u05D1\"<\n" }).ToJson();
        Assert.InRange(System.Text.Encoding.UTF8.GetByteCount(json), 100_000, 256 * 1024);
        using var doc = JsonDocument.Parse(json);
        Assert.Equal("\u05D1\"<\n", doc.RootElement.GetProperty("description").GetString());
        Assert.Equal(ReportPayloadBuilder.MaxLog, doc.RootElement.GetProperty("log").GetString()!.Length);
    }

    [Theory]
    [InlineData(SendKind.Crash, "", true)]
    [InlineData(SendKind.Problem, "too short", false)]
    [InlineData(SendKind.Problem, "  It doesn't open  ", true)]
    [InlineData(SendKind.Suggestion, "", false)]
    public void Description_RequiredExceptForCrashes(SendKind kind, string text, bool ok) =>
        Assert.Equal(ok, ReportPayloadBuilder.DescriptionOk(kind, text));

    [Fact]
    public void CrashText_IsEnglish_WithTheExitCode()
    {
        Assert.Equal("Exit code: 0xC0000005 (access violation)", ReportPayloadBuilder.CrashText(0xC0000005, " "));
        Assert.Equal("exit_code", ReportPayloadBuilder.CrashReason(1, string.Empty));
        Assert.Equal("exception", ReportPayloadBuilder.CrashReason(1, "java.lang.Error"));

        // The handler of an uncaught exception ends the process with signal
        // 9; a fault and an abort end it with a "core" signal.
        Assert.Equal("exception", ReportPayloadBuilder.CrashReason(0xE0A00009, "java.lang.Error"));
        Assert.Equal("native_crash", ReportPayloadBuilder.CrashReason(0xE0A0008B, "the process was ended by signal 11 (core)"));
        Assert.Equal("native_crash", ReportPayloadBuilder.CrashReason(0xC0000005, string.Empty));
    }

    [Fact]
    public void Endpoint_NotConfigured_MeansNoSendButton()
    {
        Assert.Null(ReportEndpoint.Resolve(null, url: string.Empty, key: string.Empty));
        Assert.Null(ReportEndpoint.Resolve(_ => null, url: string.Empty));
        Assert.Null(ReportEndpoint.Resolve(null, url: "http://reports.example.org"));
        Assert.Equal(new Uri("http://127.0.0.1:8787/"), ReportEndpoint.Resolve(n => n == ReportEndpoint.UrlVariable ? "http://127.0.0.1:8787/" : "x", url: string.Empty)!.BaseUri);
        var config = ReportEndpoint.Resolve(n => n == ReportEndpoint.UrlVariable ? "https://reports.test" : "k", url: string.Empty);
        Assert.Equal("k", config!.Key);

        var paths = new AndrunaPaths(Path.Combine(Path.GetTempPath(), "andruna-tests-" + Guid.NewGuid().ToString("N")));
        var vm = new DiagnosticsViewModel(new ServiceConnection(new SysdClient("andruna-tests-none"), new FakeHost(false)), () => new SysdClient("andruna-tests-none"), paths, new KeyStrings(), "en-US", "0.1.0");
        Assert.False(vm.CanSend);
        Assert.True(new DiagnosticsViewModel(new ServiceConnection(new SysdClient("andruna-tests-none"), new FakeHost(false)), () => new SysdClient("andruna-tests-none"), paths, new KeyStrings(), "en-US", "0.1.0") { SendEndpoint = Endpoint }.CanSend);
    }

    [Fact]
    public async Task Send_PostsJsonWithTheKey_AndReadsTheIssue()
    {
        var handler = FakeHttpHandler.Returning(HttpStatusCode.Created, """{"ok":true,"issue":42,"url":"https://github.com/abaye123/andruna/issues/42","duplicate":false,"error":null}""");
        var result = await new ReportClient(new HttpClient(handler), Endpoint).SendAsync(Payload());

        Assert.True(result.Ok);
        Assert.Equal((42, "https://github.com/abaye123/andruna/issues/42", false), (result.Issue, result.IssueUrl!.AbsoluteUri, result.Duplicate));
        var (request, body) = Assert.Single(handler.Requests);
        Assert.Equal((HttpMethod.Post, "https://reports.test/report"), (request.Method, request.RequestUri!.AbsoluteUri));
        Assert.Equal("k3y", request.Headers.GetValues("X-Report-Key").Single());
        Assert.Equal(Payload().ToJson(), body);
    }

    [Fact]
    public async Task Send_Duplicate_IsReported()
    {
        var handler = FakeHttpHandler.Returning(HttpStatusCode.OK, """{"ok":true,"issue":7,"url":"https://github.com/abaye123/andruna/issues/7","duplicate":true,"error":null}""");
        var result = await new ReportClient(new HttpClient(handler), Endpoint).SendAsync(Payload());
        Assert.True(result is { Ok: true, Duplicate: true, Issue: 7 });
    }

    [Theory]
    [InlineData(HttpStatusCode.TooManyRequests, """{"ok":false,"issue":null,"url":null,"duplicate":false,"error":"too_many"}""", SendFailure.TooMany, "too_many")]
    [InlineData(HttpStatusCode.BadRequest, """{"ok":false,"error":"description_too_short"}""", SendFailure.Invalid, "description_too_short")]
    [InlineData(HttpStatusCode.Unauthorized, """{"ok":false,"error":"unauthorized"}""", SendFailure.Refused, "unauthorized")]
    [InlineData(HttpStatusCode.Forbidden, """{"ok":false,"error":"forbidden"}""", SendFailure.Refused, "forbidden")]
    [InlineData(HttpStatusCode.BadGateway, """{"ok":false,"error":"github_error"}""", SendFailure.Server, "github_error")]
    public async Task Send_JsonErrors_AreClassified(HttpStatusCode status, string body, SendFailure failure, string error)
    {
        var result = await new ReportClient(new HttpClient(FakeHttpHandler.Returning(status, body)), Endpoint).SendAsync(Payload());
        Assert.Equal((failure, error, (int)status), (result.Failure, result.Error, result.Status));
    }

    [Theory]
    [InlineData(HttpStatusCode.OK, "<!DOCTYPE html><html><body>The site is blocked by your filter</body></html>", "text/html")]
    [InlineData(HttpStatusCode.Forbidden, "<html><head><title>Blocked</title></head></html>", "text/html")]
    [InlineData((HttpStatusCode)418, "<html>blocked</html>", "text/plain")]
    [InlineData(HttpStatusCode.OK, "Access denied", "text/plain")]
    [InlineData(HttpStatusCode.OK, """{"status":"blocked"}""", "application/json")]
    public async Task Send_ABlockPage_IsExplainedAsTheFilter(HttpStatusCode status, string body, string mediaType)
    {
        var result = await new ReportClient(new HttpClient(FakeHttpHandler.Returning(status, body, mediaType)), Endpoint).SendAsync(Payload());
        Assert.Equal(SendFailure.Blocked, result.Failure);
        Assert.False(result.Ok);
    }

    [Fact]
    public async Task Send_ASuccessWithoutAnHttpsIssueLink_IsNotTrusted()
    {
        var handler = FakeHttpHandler.Returning(HttpStatusCode.Created, """{"ok":true,"issue":1,"url":"javascript:alert(1)"}""");
        var result = await new ReportClient(new HttpClient(handler), Endpoint).SendAsync(Payload());
        Assert.False(result.Ok);
    }

    [Fact]
    public async Task Send_NoAnswerInTime_IsATimeout()
    {
        var handler = new FakeHttpHandler(async (_, cancel) =>
        {
            await Task.Delay(TimeSpan.FromSeconds(30), cancel);
            return new HttpResponseMessage(HttpStatusCode.OK);
        });
        var result = await new ReportClient(new HttpClient(handler), Endpoint, TimeSpan.FromMilliseconds(100)).SendAsync(Payload());
        Assert.Equal(SendFailure.Timeout, result.Failure);
    }

    [Fact]
    public async Task Send_NoConnection_AndABrokenTlsHandshake_AreTold()
    {
        var down = new FakeHttpHandler((_, _) => throw new HttpRequestException(HttpRequestError.NameResolutionError, "no such host"));
        Assert.Equal(SendFailure.Network, (await new ReportClient(new HttpClient(down), Endpoint).SendAsync(Payload())).Failure);

        var tls = new FakeHttpHandler((_, _) => throw new HttpRequestException("ssl", new AuthenticationException("untrusted root")));
        Assert.Equal(SendFailure.Blocked, (await new ReportClient(new HttpClient(tls), Endpoint).SendAsync(Payload())).Failure);
    }

    [Fact]
    public async Task Send_CancelledByTheUser_IsNotATimeout()
    {
        using var cancel = new CancellationTokenSource();
        var handler = new FakeHttpHandler(async (_, token) =>
        {
            await cancel.CancelAsync();
            await Task.Delay(TimeSpan.FromSeconds(30), token);
            return new HttpResponseMessage(HttpStatusCode.OK);
        });
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => new ReportClient(new HttpClient(handler), Endpoint).SendAsync(Payload(), cancel.Token));
    }

    [Fact]
    public void LaunchRequest_CarriesTheCrashForSending()
    {
        var r = new LaunchRequest("report", "com.example.notes") { CrashSummary = "Notes stopped", CrashExitCode = 0xC0000005, CrashReason = string.Empty };
        Assert.True(r is { CrashSummary: "Notes stopped", CrashExitCode: 0xC0000005 });
    }
}
