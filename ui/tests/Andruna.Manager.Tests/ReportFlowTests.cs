using System.Buffers.Binary;
using System.Net;
using System.Text;
using System.Text.Json;
using Andruna.Manager.Core.Diagnostics;
using Andruna.Manager.Core.Platform;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Tests;

/// <summary>The one report flow with pictures (ADR 0261): what of the logs goes, the pictures, and the two requests.</summary>
public sealed class ReportFlowTests : IDisposable
{
    private const string Filed = """{"ok":true,"issue":42,"url":"https://github.com/abaye123/andruna/issues/42","duplicate":false,"error":null""";
    private static readonly RedactionContext Pc = new("dana", "DESKTOP-7Q2", [@"C:\Users\dana"]);
    private static readonly ReportEndpointConfig Endpoint = new(new Uri("https://reports.test/"), "k3y");
    private readonly AndrunaPaths _paths = new(Path.Combine(Path.GetTempPath(), "andruna-tests-" + Guid.NewGuid().ToString("N")));

    public void Dispose()
    {
        if (Directory.Exists(_paths.Root))
        {
            Directory.Delete(_paths.Root, recursive: true);
        }
    }

    private DiagnosticsViewModel Vm() => new(
        new ServiceConnection(new SysdClient("andruna-tests-none"), new FakeHost(false)), () => new SysdClient("andruna-tests-none"), _paths, new KeyStrings(), "en-US", "0.1.0", Pc);

    [Theory]
    [InlineData("ts=1 event=app_output package=a.b line=\"x\"", "a.b")]
    [InlineData("ts=1 event=app_output package=a.b", "a.b")]
    [InlineData("package=\"a.b\" x=1", "a.b")]
    [InlineData("ts=1 event=app_output line=\"say \\\" package=evil.app \" package=a.b", "a.b")]
    [InlineData("ts=1 event=x other_package=a.b", null)]
    [InlineData("ts=1 event=x line=\"package=a.b\"", null)]
    [InlineData("", null)]
    public void Field_IsReadOutsideQuotes(string line, string? value) => Assert.Equal(value, ReportLogs.Field(line, "package"));

    [Fact]
    public void Split_GivesTheAppItsLines_AndLeavesOutWhatOtherAppsPrinted()
    {
        string[] lines =
        [
            "ts=1 event=ready",
            "ts=2 event=app_output package=a.b line=\"mine\"",
            "ts=3 event=app_output package=c.d line=\"private chat of another app\"",
            "ts=4 event=host_exited package=c.d code=1",
            "ts=5 event=app_output package=com.google.android.gms line=\"push\"",
            "ts=6 event=host_started package=a.b",
        ];
        var (app, system) = ReportLogs.Split(lines, "a.b");
        Assert.Equal([lines[1], lines[5]], app);
        Assert.Equal([lines[0], lines[3], lines[4]], system);
        Assert.Equal((0, 6), (ReportLogs.Split(lines, null).App.Count, ReportLogs.Split(lines, null).System.Count));
    }

    [Fact]
    public void Compose_SharesTheRoom_AndShortPartsLeaveTheirs()
    {
        static string Lines(string name, int count) => string.Join("\n", Enumerable.Range(0, count).Select(i => $"{name} {i:D5}"));
        var all = ReportLogs.Compose([new("app log", Lines("a", 9000), 32_000), new("sysd.log", Lines("s", 9000), 8_000), new("launch.log", "one line", 4_000), new("host.log", string.Empty, 4_000)], 50_000);
        Assert.True(all.Length is > 49_900 and <= 50_000, all.Length.ToString());
        Assert.DoesNotContain("host.log", all, StringComparison.Ordinal);
        Assert.Contains("one line", all, StringComparison.Ordinal);
        Assert.Contains("a 08999", all, StringComparison.Ordinal);
        Assert.EndsWith("one line", all, StringComparison.Ordinal);
        var app = all[..all.IndexOf("== sysd.log ==", StringComparison.Ordinal)];
        Assert.True(app.Length > 32_000);

        // Less room (a crash's details stand before it): every part still has its newest lines.
        var less = ReportLogs.Compose([new("app log", Lines("a", 9000), 32_000), new("sysd.log", Lines("s", 9000), 8_000)], 26_000);
        Assert.True(less.Length <= 26_000);
        Assert.Contains("a 08999", less, StringComparison.Ordinal);
        Assert.EndsWith("s 08999", less, StringComparison.Ordinal);

        Assert.Equal(string.Empty, ReportLogs.Compose([], 100));
        Assert.Equal(string.Empty, ReportLogs.Compose([new("x", "y", 1)], 3));
    }

    [Fact]
    public void Payload_CarriesTheLogsThatAreTicked()
    {
        Directory.CreateDirectory(_paths.Logs);
        File.WriteAllLines(Path.Combine(_paths.Logs, "sysd.1.log"), ["ts=0 event=app_output package=a.b line=\"before the file changed, by dana\""]);
        File.WriteAllLines(Path.Combine(_paths.Logs, "sysd.log"), [
            "ts=1 event=app_output package=a.b line=\"mine\"",
            .. Enumerable.Range(0, 5000).Select(i => $"ts=2 event=app_output package=c.d line=\"noise {i}\""),
            "ts=3 event=listening",
        ]);
        string Log(bool app, bool system, string? package = "a.b", SendKind kind = SendKind.Problem) =>
            Vm().BuildSendPayload(kind, package, "it does not work", appLog: app, systemLog: system).Log;

        var both = Log(true, true);
        Assert.Contains("== app log ==\nts=0 event=app_output package=a.b line=\"before the file changed, by <user>\"\nts=1", both, StringComparison.Ordinal);
        Assert.Contains("== sysd.log ==\nts=3 event=listening", both, StringComparison.Ordinal);
        Assert.DoesNotContain("noise", both, StringComparison.Ordinal);
        Assert.DoesNotContain("listening", Log(true, false), StringComparison.Ordinal);

        // Without the app's log its lines are not in the system's either.
        Assert.DoesNotContain("mine", Log(false, true), StringComparison.Ordinal);
        Assert.Equal(string.Empty, Log(false, false));
        Assert.Equal(string.Empty, Log(true, true, kind: SendKind.Suggestion));

        // About no app: the end of the whole log.
        Assert.Contains("noise 4999", Log(true, true, null), StringComparison.Ordinal);
        Assert.DoesNotContain("app log", Log(true, true, null), StringComparison.Ordinal);
    }

    [Fact]
    public async Task ASavedReport_HasTheTextAndThePictures_AndUnsentPicturesCanBeSaved()
    {
        ReportPicture[] pictures = [new([1, 2], "image/png"), new([3], "image/jpeg")];
        var zip = Path.Combine(_paths.Root, "report.zip");
        await Vm().SaveReportAsync(zip, "summary", "dana wrote this", pictures);
        using (var archive = System.IO.Compression.ZipFile.OpenRead(zip))
        {
            Assert.Equal(["description.txt", "pictures/1.png", "pictures/2.jpg", "summary.txt"], archive.Entries.Select(e => e.FullName).Order());
            using var text = new StreamReader(archive.GetEntry("description.txt")!.Open());
            Assert.Equal("<user> wrote this", await text.ReadToEndAsync());
        }

        var files = Vm().SavePictures(pictures, new DateTime(2026, 12, 23, 10, 11, 12));
        Assert.Equal(["1.png", "2.jpg"], files.Select(Path.GetFileName));
        Assert.Equal([1, 2], File.ReadAllBytes(files[0]));
    }

    private static ReportPayload Payload() => ReportPayloadBuilder.Build(
        SendKind.Problem, "a.b", "0.1.0", "10", "X64", "en-US", "the list is empty", null, 0, null, null, Pc);

    private static ReportPicture[] Pictures(int count) => Enumerable.Range(0, count).Select(i => new ReportPicture([1, 2, (byte)i], "image/png")).ToArray();

    private static (ReportClient Client, List<(string Url, string Type, string Body)> Sent) Worker(params (HttpStatusCode Status, string Body)[] answers)
    {
        var sent = new List<(string, string, string)>();
        var handler = new FakeHttpHandler(async (request, cancel) =>
        {
            Assert.Equal("k3y", request.Headers.GetValues("X-Report-Key").Single());
            var body = Encoding.Latin1.GetString(await request.Content!.ReadAsByteArrayAsync(cancel));
            sent.Add((request.RequestUri!.AbsoluteUri, request.Content.Headers.ContentType!.ToString(), body));
            var (status, text) = answers[sent.Count - 1];
            return new HttpResponseMessage(status) { Content = new StringContent(text, Encoding.UTF8, "application/json") };
        });
        return (new ReportClient(new HttpClient(handler), Endpoint), sent);
    }

    [Fact]
    public async Task Pictures_FollowTheReport_WithItsTicket()
    {
        var (client, sent) = Worker(
            (HttpStatusCode.Created, Filed + ""","pictures":{"upload":"00112233445566778899aabbccddeeff","error":null}}"""),
            (HttpStatusCode.OK, Filed + "}"));
        var result = await client.SendAsync(Payload(), Pictures(3));

        Assert.True(result is { Ok: true, Issue: 42, Pictures: PicturesResult.Sent });
        Assert.Equal(2, sent.Count);
        Assert.Equal(3, JsonDocument.Parse(sent[0].Body).RootElement.GetProperty("pictures").GetInt32());
        Assert.Equal("https://reports.test/pictures?ticket=00112233445566778899aabbccddeeff", sent[1].Url);
        Assert.Matches("^multipart/form-data; boundary=[a-z0-9-]+$", sent[1].Type);
        Assert.Equal(3, sent[1].Body.Split("form-data; name=\"picture\"; filename=\"").Length - 1);
        Assert.Equal(3, sent[1].Body.Split("Content-Type: image/png").Length - 1);
    }

    [Fact]
    public async Task NoPictures_IsTheReportOfBefore()
    {
        var (client, sent) = Worker((HttpStatusCode.Created, Filed + "}"));
        var result = await client.SendAsync(Payload(), []);
        Assert.True(result is { Ok: true, Pictures: PicturesResult.None });
        Assert.Equal(Payload().ToJson(), Assert.Single(sent).Body);
        Assert.DoesNotContain("pictures", sent[0].Body, StringComparison.Ordinal);
    }

    /// <summary>An older worker, and one without a place for pictures: the report is filed, and the user hears the rest.</summary>
    [Theory]
    [InlineData("}")]
    [InlineData(""","pictures":{"upload":null,"error":"not_configured"}}""")]
    [InlineData(""","pictures":7}""")]
    public async Task AWorkerWithoutPictures_StillFilesTheReport(string rest)
    {
        var (client, sent) = Worker((HttpStatusCode.Created, Filed + rest));
        var result = await client.SendAsync(Payload(), Pictures(1));
        Assert.True(result is { Ok: true, Issue: 42, Pictures: PicturesResult.NotSupported });
        Assert.Single(sent);
    }

    [Fact]
    public async Task PicturesThatFail_DoNotLoseTheReport()
    {
        const string ticket = ""","pictures":{"upload":"00112233445566778899aabbccddeeff","error":null}}""";
        var (client, _) = Worker((HttpStatusCode.Created, Filed + ticket), (HttpStatusCode.BadGateway, """{"ok":false,"error":"github_error"}"""));
        Assert.True(await client.SendAsync(Payload(), Pictures(1)) is { Ok: true, Issue: 42, Pictures: PicturesResult.Failed });

        // Cancelled during the upload: filed all the same.
        using var cancel = new CancellationTokenSource();
        var handler = new FakeHttpHandler(async (request, token) =>
        {
            if (request.RequestUri!.AbsolutePath == "/pictures")
            {
                await cancel.CancelAsync();
                await Task.Delay(TimeSpan.FromSeconds(30), token);
            }

            return new HttpResponseMessage(HttpStatusCode.Created) { Content = new StringContent(Filed + ticket, Encoding.UTF8, "application/json") };
        });
        var result = await new ReportClient(new HttpClient(handler), Endpoint).SendAsync(Payload(), Pictures(1), cancel.Token);
        Assert.True(result is { Ok: true, Pictures: PicturesResult.Failed });

        // A report that was not filed: no picture is sent.
        var (refused, sent) = Worker((HttpStatusCode.TooManyRequests, """{"ok":false,"error":"too_many"}"""));
        Assert.Equal(SendFailure.TooMany, (await refused.SendAsync(Payload(), Pictures(4))).Failure);
        Assert.Single(sent);
    }

    [Fact]
    public void Preview_SaysHowManyPicturesGo()
    {
        Assert.Contains("Pictures: 2", (Payload() with { Pictures = 2 }).Preview(), StringComparison.Ordinal);
        Assert.DoesNotContain("Pictures", Payload().Preview(), StringComparison.Ordinal);
    }

    [Fact]
    public void BlackOut_ErasesThePixels()
    {
        var pixels = Enumerable.Repeat((byte)200, 4 * 3 * 4).ToArray();
        ReportPictures.BlackOut(pixels, 4, 3, [new(1, 1, 2, 5), new(-3, 0, 4, 1), new(9, 9, 1, 1)]);
        var black = Enumerable.Range(0, 12).Where(i => pixels[i * 4] == 0 && pixels[(i * 4) + 1] == 0 && pixels[(i * 4) + 2] == 0 && pixels[(i * 4) + 3] == 255);
        Assert.Equal([0, 5, 6, 9, 10], black);
        Assert.Equal(7 * 4, pixels.Count(b => b == 200));
    }

    [Fact]
    public void Covered_IsEveryPixelTheRectangleTouches()
    {
        // Shown at half its size, drawn from the bottom right corner.
        Assert.Equal(new PixelRect(20, 40, 21, 60), ReportPictures.Covered(20.2, 50, 10, 20, 0.5, 200, 100));
        Assert.Equal(new PixelRect(0, 0, 200, 100), ReportPictures.Covered(-5, -5, 500, 500, 0.5, 200, 100));
        Assert.Null(ReportPictures.Covered(3, 3, 3, 9, 1, 200, 100));
        Assert.Null(ReportPictures.Covered(300, 3, 400, 9, 1, 200, 100));
    }

    [Theory]
    [InlineData(800, 600, 800, 600)]
    [InlineData(3840, 2160, 1920, 1080)]
    [InlineData(1, 9000, 1, 1920)]
    public void Fit_NeverEnlarges(int w, int h, int fw, int fh) => Assert.Equal((fw, fh), ReportPictures.Fit(w, h));

    [Fact]
    public void Flatten_LeavesNothingBehindTransparency()
    {
        byte[] p = [10, 20, 30, 255, 0, 0, 0, 0, 50, 50, 50, 128];
        ReportPictures.Flatten(p);
        Assert.Equal([10, 20, 30, 255, 255, 255, 255, 255, 177, 177, 177, 255], p);
    }

    private static byte[] Chunk(string name, params byte[] data)
    {
        var c = new byte[data.Length + 12];
        BinaryPrimitives.WriteInt32BigEndian(c, data.Length);
        Encoding.ASCII.GetBytes(name, c.AsSpan(4));
        data.CopyTo(c, 8);
        return c;
    }

    [Fact]
    public void Strip_DropsMetadata_AndRefusesTheRest()
    {
        byte[] signature = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        byte[] clean = [.. signature, .. Chunk("IHDR", new byte[13]), .. Chunk("IDAT", 1, 2), .. Chunk("IEND")];
        byte[] dirty = [.. signature, .. Chunk("IHDR", new byte[13]), .. Chunk("tEXt", 65), .. Chunk("eXIf", 1), .. Chunk("IDAT", 1, 2), .. Chunk("IEND"), 9, 9];
        var png = ReportPictures.Strip(dirty)!;
        Assert.Equal(clean, png.Bytes);
        Assert.Equal("image/png", png.MediaType);
        Assert.Null(ReportPictures.Strip(dirty[..^20]));

        byte[] jpegClean = [0xFF, 0xD8, 0xFF, 0xE0, 0, 3, 1, 0xFF, 0xDA, 0, 2, 7, 0xFF, 0x00, 8, 0xFF, 0xD0, 9, 0xFF, 0xD9];
        byte[] jpegDirty = [0xFF, 0xD8, 0xFF, 0xE0, 0, 3, 1, 0xFF, 0xE1, 0, 4, 5, 5, 0xFF, 0xFE, 0, 3, 6, .. jpegClean[7..], 1, 2, 3];
        var jpeg = ReportPictures.Strip(jpegDirty)!;
        Assert.Equal(jpegClean, jpeg.Bytes);
        Assert.Equal("image/jpeg", jpeg.MediaType);
        Assert.Null(ReportPictures.Strip(jpegDirty[..^6]));

        Assert.Null(ReportPictures.Strip([]));
        Assert.Null(ReportPictures.Strip("<svg/>"u8.ToArray()));
        Assert.Null(ReportPictures.Strip([.. signature, .. Chunk("IHDR", new byte[13]), .. Chunk("IDAT", new byte[ReportPictures.MaxBytes]), .. Chunk("IEND")]));
    }

    [Fact]
    public void Capture_IsTakenOnce_AndStaleOnesGo()
    {
        var folder = ReportCapture.Folder(_paths);
        Assert.Null(ReportCapture.Take(_paths, new string('a', 32)));
        Directory.CreateDirectory(folder);
        string File1(char c) => Path.Combine(folder, new string(c, 32) + ".png");
        File.WriteAllBytes(File1('a'), [1, 2, 3]);
        File.WriteAllBytes(File1('b'), [4]);
        File.WriteAllBytes(File1('c'), [5]);
        File.SetLastWriteTimeUtc(File1('b'), DateTime.UtcNow.AddHours(-1));
        var other = Path.Combine(folder, "notes.png");
        File.WriteAllBytes(other, [6]);
        File.SetLastWriteTimeUtc(other, DateTime.UtcNow.AddHours(-1));

        Assert.Equal([1, 2, 3], ReportCapture.Take(_paths, new string('a', 32)));
        Assert.Null(ReportCapture.Take(_paths, new string('a', 32)));
        Assert.Equal([false, false, true, true], new[] { File1('a'), File1('b'), File1('c'), other }.Select(File.Exists));

        // Only a name sysd gives, never a path.
        Assert.Null(ReportCapture.Take(_paths, "notes"));
        Assert.Null(ReportCapture.Take(_paths, @"..\report-capture\" + new string('c', 32)));
        Assert.Null(ReportCapture.Take(_paths, ReportCapture.Protected));
        Assert.True(File.Exists(File1('c')) && File.Exists(other));
    }

    [Fact]
    public void LaunchRequest_OpensTheReport()
    {
        var r = LaunchRequest.Parse(["--report", "com.example.maps", "--capture", "protected"]);
        Assert.Equal(("report", "com.example.maps", "protected"), (r.Page, r.Package, r.Capture));
        Assert.Equal("library", LaunchRequest.Parse(["--report"]).Page);
    }
}
