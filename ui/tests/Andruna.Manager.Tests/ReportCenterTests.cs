using System.Globalization;
using System.Text;
using System.Text.Json;
using Andruna.Manager.Core.Diagnostics;
using Andruna.Manager.Core.Platform;
using Andruna.Manager.Core.Reports;
using Andruna.Manager.Core.Settings;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Tests;

/// <summary>Installation files with a report, and the report center (ADR 0266), against a worker on the loopback address.</summary>
public sealed class ReportCenterTests : IDisposable
{
    private const string Package = "com.example.maps";
    private static readonly FilesOffer Offer = new(524_288_000, 60, 65_536, 30);

    private readonly string _root = Directory.CreateTempSubdirectory("andruna-center-").FullName;
    private readonly AndrunaPaths _paths;
    private readonly FakeReportWorker _worker = new();
    private readonly HttpClient _http = ReportClient.NewHttpClient();
    private readonly FollowStore _store;
    private readonly ReportService _service;
    private readonly List<string> _steps = [];
    private readonly List<TimeSpan> _waits = [];

    public ReportCenterTests()
    {
        _paths = new AndrunaPaths(_root);
        _store = new FollowStore(StoreFile);
        _service = new ReportService(_http, _worker.Endpoint);
    }

    private string StoreFile => Path.Combine(_root, "diagnostics", "my-reports.json");

    public void Dispose()
    {
        _worker.Dispose();
        _http.Dispose();
        Directory.Delete(_root, recursive: true);
    }

    private static ReportPayload Payload() => ReportPayloadBuilder.Build(
        SendKind.Problem, Package, "0.1.0", "10.0.26100", "X64", "he-IL", "The map stays black.", null, 0, null, null, new RedactionContext("someone", "PC", []));

    /// <summary>An app of <paramref name="sizes"/>.Length files, with data beside them.</summary>
    private IReadOnlyList<string> App(params int[] sizes)
    {
        var dir = _paths.AppDir(Package);
        Directory.CreateDirectory(dir);
        for (var i = 0; i < sizes.Length; i++)
        {
            var bytes = new byte[sizes[i]];
            new Random(i + 1).NextBytes(bytes);
            File.WriteAllBytes(Path.Combine(dir, i == 0 ? "base.apk" : $"split_config.{i}.apk"), bytes);
        }

        File.WriteAllText(Path.Combine(dir, "oat.odex"), "private");
        Directory.CreateDirectory(_paths.DataDir(Package));
        File.WriteAllText(Path.Combine(_paths.DataDir(Package), "secret.apk"), "private");
        return InstallationFiles.PathsOf(_paths, Package);
    }

    private ReportSendFlow Flow(Func<TimeSpan, CancellationToken, Task>? delay = null)
    {
        var flow = new ReportSendFlow(_http, _worker.Endpoint, _service, _store, new KeyStrings(), a => a(), delay ?? ((t, _) =>
        {
            _waits.Add(t);
            return Task.CompletedTask;
        }));
        flow.PropertyChanged += (_, _) =>
        {
            lock (_steps)
            {
                if (_steps.LastOrDefault() != flow.Step.ToString())
                {
                    _steps.Add(flow.Step.ToString());
                }
            }
        };
        return flow;
    }

    private static SendRequest Request(IReadOnlyList<string> apks, ReplySecret? secret = null, FilesOffer? offer = null) =>
        new(Payload, [], apks, offer ?? Offer, secret ?? ReplySecret.New(), "Maps: the map stays black");

    private int Puts => _worker.Lines().Count(l => l.StartsWith("PUT", StringComparison.Ordinal));

    [Fact]
    public async Task Files_FollowTheReport_WithRealProgress()
    {
        var apks = App(200_000, 10, 65_536);
        Assert.Equal(3, apks.Count);
        var flow = Flow();
        var percents = new List<double>();
        flow.PropertyChanged += (_, _) =>
        {
            if (flow.Step == SendStep.SendingFiles)
            {
                percents.Add(flow.Percent);
            }
        };
        var secret = ReplySecret.New();
        Assert.True(await flow.SendAsync(Request(apks, secret)));

        var outcome = flow.Outcome!;
        Assert.Equal(FilesResult.Sent, outcome.Files);
        Assert.Equal(["base.apk", "split_config.1.apk", "split_config.2.apk"], outcome.Arrived);
        Assert.Empty(outcome.Missing);
        Assert.All(Enumerable.Range(0, 3), i => Assert.True(_worker.IsWhole(i)));
        Assert.Equal(4 + 1 + 1, Puts);

        // The report was filed before any file, and says nothing of the app's data.
        Assert.Equal("POST /report", _worker.Lines()[0]);
        Assert.DoesNotContain("secret.apk", Encoding.UTF8.GetString(_worker.Requests[0].Body), StringComparison.Ordinal);
        Assert.Equal(secret.Hash, _worker.Requests[0].Json.GetProperty("reporter").GetString());
        Assert.DoesNotContain(secret.Value, Encoding.UTF8.GetString(_worker.Requests[0].Body), StringComparison.Ordinal);
        Assert.Equal(["Preparing", "CheckingFiles", "SendingReport", "SendingFiles", "Finishing", "Idle"], _steps);
        Assert.Equal(percents.Order(), percents);
        Assert.Contains(percents, p => p is > 0 and < 100);

        // Remembered as the user's own, and followed.
        Assert.True(_store.Get(42) is { Mine: true, Followed: true, HasNews: false } kept && kept.Secret == secret.Value);
    }

    [Fact]
    public async Task ACutConnection_GoesOnFromWhereItStopped()
    {
        var apks = App(400_000);
        var cuts = 0;
        _worker.Cut = line => line.StartsWith("PUT /files/0/4?", StringComparison.Ordinal) && cuts++ < 3 ? 30_000 : null;
        var flow = Flow();
        await flow.SendAsync(Request(apks));

        Assert.Equal(FilesResult.Sent, flow.Outcome!.Files);
        Assert.True(_worker.IsWhole(0));
        Assert.Equal(4, cuts);
        // Every part once: nothing that had arrived was sent again.
        Assert.Equal(7, Puts);
        Assert.Contains("Waiting", _steps);
        Assert.Equal([2.0, 5.0, 10.0], _waits.Select(w => w.TotalSeconds));
    }

    [Fact]
    public async Task WhileItWaits_TheUserSeesWhy_AndMayTryAtOnce()
    {
        var apks = App(70_000);
        var down = true;
        _worker.Cut = line => down && line.StartsWith("PUT", StringComparison.Ordinal) ? 100 : null;
        var waiting = new TaskCompletionSource();
        var flow = Flow((_, cancel) =>
        {
            waiting.TrySetResult();
            return Task.Delay(Timeout.Infinite, cancel);
        });
        var send = flow.SendAsync(Request(apks));
        await waiting.Task.WaitAsync(TimeSpan.FromSeconds(20));
        Assert.True(flow is { Step: SendStep.Waiting, CanRetryNow: true, CanCancel: true, IsRunning: true, StepText: "SendStepWaitingNetwork", FiledText: "SendStepFiled:42" });
        // A second report does not start beside it.
        Assert.False(await flow.SendAsync(Request([])));

        down = false;
        flow.RetryNow();
        Assert.True(await send.WaitAsync(TimeSpan.FromSeconds(20)));
        Assert.Equal(FilesResult.Sent, flow.Outcome!.Files);
        Assert.False(flow.IsRunning);
    }

    [Fact]
    public async Task Cancel_KeepsTheReport_AndDeletesWhatArrived()
    {
        var apks = App(300_000);
        var flow = Flow();
        _worker.Answer = r =>
        {
            if (r.Path.StartsWith("/files/0/2?", StringComparison.Ordinal))
            {
                flow.Cancel();
            }

            return null;
        };
        await flow.SendAsync(Request(apks));
        Assert.True(flow.Outcome is { Cancelled: false, Report.Ok: true, Files: FilesResult.Cancelled });
        Assert.True(_worker.Cancelled);
        Assert.True(_store.Get(42)!.Mine);
    }

    [Theory]
    [InlineData(503, """{"ok":false,"error":"storage_failed"}""")]
    [InlineData(200, """{"ok":true,"cancelled":false}""")]
    [InlineData(200, "<html>blocked</html>")]
    public async Task Cancel_SaysDeletedOnlyWhenTheServiceDid(int status, string body)
    {
        var flow = Flow();
        _worker.Answer = r =>
        {
            if (r.Path.StartsWith("/files/0/2?", StringComparison.Ordinal))
            {
                flow.Cancel();
            }

            return r.Method == "DELETE" ? (status, body) : null;
        };
        await flow.SendAsync(Request(App(300_000)));
        Assert.True(flow.Outcome is { Report.Ok: true, Files: FilesResult.Stopped });
    }

    [Fact]
    public async Task Report_TriedAgain_IsTheSameOne_UntilItIsChanged()
    {
        var draft = new DraftSecret();
        var first = draft.Value;
        draft.Changed("a");
        draft.Tried("a", 1);
        draft.Changed("a", 1);
        Assert.Same(first, draft.Value);
        var flow = Flow();
        _worker.Answer = r => (409, """{"ok":false,"error":"in_progress"}""");
        await flow.SendAsync(Request([], draft.Value));
        // As unknown as no answer, and not the user's mistake.
        Assert.Equal(SendFailure.Timeout, flow.Outcome!.Report.Failure);
        await flow.SendAsync(Request([], draft.Value));
        draft.Changed("b", 1);
        Assert.NotEqual(first, draft.Value);
        await flow.SendAsync(Request([], draft.Value));

        var ids = _worker.Requests.Select(r => r.Json.GetProperty("request_id").GetString()!).ToList();
        Assert.Equal(ids[0], ids[1]);
        Assert.NotEqual(ids[1], ids[2]);
        Assert.All(ids, id => Assert.Matches("^[0-9a-f]{32}$", id));
        Assert.DoesNotContain(ids[0], first.Hash + first.Value, StringComparison.Ordinal);
    }

    [Fact]
    public async Task Draft_OutlivesItsPage_AndIsPostedUnderItsFirstNumber()
    {
        var fail = true;
        _worker.Answer = r => r.Method == "POST" && fail ? (502, """{"ok":false,"error":"github_error"}""") : Center(r);
        var drafts = new IssueDrafts(_service, _store, new KeyStrings());
        var vm = drafts.Get(5);
        await vm.LoadAsync();
        vm.Reply = "thanks";
        await vm.SendReplyAsync();

        // Back, another report, and this one again.
        var other = drafts.Get(6);
        Assert.Empty(other.Reply);
        var again = drafts.Get(5);
        Assert.True(again is { Reply: "thanks", ReplyProblemText: "ReportCenterServer" });
        await again.LoadAsync();
        Assert.Equal(3, again.Posts.Count);
        fail = false;
        await again.SendReplyAsync();
        var ids = _worker.Requests.Where(r => r.Method == "POST").Select(r => r.Json.GetProperty("request_id").GetString()).ToList();
        Assert.Equal(2, ids.Count);
        Assert.Equal(ids[0], ids[1]);

        // Posted: nothing is left to keep.
        Assert.False(again.HasDraft);
        Assert.NotSame(again, drafts.Get(5));
    }

    [Fact]
    public async Task Draft_OnItsWay_IsNotLostWithThePage()
    {
        _worker.Answer = r => Center(r);
        var drafts = new IssueDrafts(_service, _store, new KeyStrings());
        var vm = drafts.Get(5);
        await vm.LoadAsync();
        vm.Reply = "thanks";
        var sending = vm.SendReplyAsync();
        drafts.Get(6);
        Assert.Same(vm, drafts.Get(5));
        await sending;
        Assert.True(vm is { HasReplied: true, HasDraft: false });
    }

    [Fact]
    public async Task CancelBeforeTheReport_SaysWhetherItMayHaveArrived()
    {
        var flow = Flow();
        _worker.Answer = _ =>
        {
            flow.Cancel();
            Thread.Sleep(300);
            return null;
        };
        await flow.SendAsync(Request([]));
        Assert.True(flow.Outcome is { Cancelled: true, MayHaveArrived: true });

        await flow.SendAsync(Request([]) with
        {
            Payload = () =>
            {
                flow.Cancel();
                return Payload();
            },
        });
        Assert.True(flow.Outcome is { Cancelled: true });
    }

    [Fact]
    public async Task ADamagedFile_IsSentOnceMore_ThenGivenUp_AndTheRestCounts()
    {
        var apks = App(100_000, 5_000);
        // What arrives of the first file is never what was sent.
        _worker.Answer = r =>
        {
            if (r.Method == "PUT" && r.Path.StartsWith("/files/0/", StringComparison.Ordinal))
            {
                r.Body[0] ^= 1;
            }

            if (r.Method == "GET" && r.Path.StartsWith("/files?", StringComparison.Ordinal))
            {
                _worker.Files[0].Parts.Clear();
            }

            return null;
        };
        var flow = Flow();
        await flow.SendAsync(Request(apks));
        Assert.Equal(FilesResult.Partial, flow.Outcome!.Files);
        Assert.Equal(["split_config.1.apk"], flow.Outcome.Arrived);
        Assert.Equal(["base.apk"], flow.Outcome.Missing);
        Assert.Equal(2 + 1 + 2, Puts);
        Assert.Single(_worker.Lines(), l => l.EndsWith("&partial=1", StringComparison.Ordinal));
    }

    [Theory]
    [InlineData(503, """{"ok":false,"error":"storage_failed"}""", 8)]
    [InlineData(200, "<html>blocked</html>", 8)]
    [InlineData(404, """{"ok":false,"error":"unknown_ticket"}""", 1)]
    public async Task AServiceThatFails_IsNotAskedForEver(int status, string body, int asked)
    {
        var apks = App(1_000);
        _worker.Answer = r => r.Path.StartsWith("/files", StringComparison.Ordinal) ? (status, body) : null;
        var flow = Flow();
        await flow.SendAsync(Request(apks));
        Assert.True(flow.Outcome is { Report: { Ok: true, Issue: 42 }, Files: FilesResult.Failed });
        Assert.Equal(["base.apk"], flow.Outcome.Missing);
        Assert.Equal(asked, _worker.Lines().Count(l => l.StartsWith("GET /files", StringComparison.Ordinal)));
    }

    [Fact]
    public async Task NoRoom_AndUnreadableFiles_StillFileTheReport()
    {
        _worker.TakesFiles = false;
        var apks = App(1_000);
        var flow = Flow();
        await flow.SendAsync(Request(apks));
        Assert.True(flow.Outcome is { Report.Ok: true, Files: FilesResult.NoRoom });

        using (File.Open(apks[0], FileMode.Open, FileAccess.ReadWrite, FileShare.None))
        {
            await flow.SendAsync(Request(apks));
        }

        Assert.True(flow.Outcome is { Report.Ok: true, Files: FilesResult.Unreadable });
        Assert.False(_worker.Requests[^1].Json.TryGetProperty("installation_files", out _));

        // An app without files, and a name that is no package.
        Assert.Empty(InstallationFiles.PathsOf(_paths, "com.example.none"));
        Assert.Empty(InstallationFiles.PathsOf(_paths, @"..\data\" + Package));
        Assert.Empty(InstallationFiles.PathsOf(_paths, ".."));
        Assert.Empty(InstallationFiles.PathsOf(_paths, string.Empty));
    }

    [Fact]
    public async Task AnOlderService_FilesTheReport_WithoutAProof()
    {
        _worker.Answer = r => r.Path == "/service" ? (404, """{"ok":false,"error":"not_found"}""")
            : (200, """{"ok":true,"issue":7,"url":"https://github.com/abaye123/andruna/issues/7","duplicate":false}""");
        Assert.True(await _service.OfferAsync() is { Ok: false, IsUnsupported: true });
        var flow = Flow();
        await flow.SendAsync(Request([]));
        Assert.True(flow.Outcome!.Report.Ok);
        Assert.True(_store.Get(7) is { Mine: true, Followed: true, Secret: null, SeenComments: null });
    }

    private static string Issue(int number, int comments = 0, string state = "open", string updated = "2026-12-24T01:00:00Z", string title = "The map stays black", string more = "") =>
        $$"""{"number":{{number}},"title":{{JsonSerializer.Serialize(title)}},"state":"{{state}}","comments":{{comments}},"created":"2026-12-20T01:00:00Z","updated":"{{updated}}","from_app":true{{more}}}""";

    private static (int Status, string Json) Activity(string oldest, bool more, params string[] issues) =>
        (200, $$"""{"ok":true,"issues":[{{string.Join(",", issues)}}],"oldest":"{{oldest}}","more":{{(more ? "true" : "false")}}}""");

    private static IssueRow Row(int number, int comments = 0, bool open = true) =>
        new(number, "t" + number, open, comments, DateTimeOffset.Parse("2026-12-23T00:00:00Z", CultureInfo.InvariantCulture));

    [Fact]
    public async Task Watcher_AsksOnlyWithFollows_AndTellsOnce()
    {
        var watcher = new FollowWatcher(_service, _store, () => true);
        var told = new List<int>();
        watcher.News += (_, news) => told.AddRange(news);
        Assert.True(await watcher.CheckAsync());
        Assert.Empty(_worker.Requests);

        _store.SetFollowed(Row(1), true);
        _store.SetFollowed(Row(2), true);
        _store.SetFollowed(Row(3), true);
        _store.SetFollowed(Row(3), false);
        var body = Activity("2026-12-01T00:00:00Z", true, Issue(1, 1), Issue(2, 0, "closed"), Issue(3, 5), Issue(9, 5));
        _worker.Answer = _ => body;
        var news = new ReportNewsViewModel(_store, watcher, new KeyStrings(), a => a());
        Assert.False(news.HasNews);
        Assert.True(await watcher.CheckAsync());
        Assert.Equal([1, 2], told.Order());
        Assert.True(news is { Count: 2, ShowsNotice: true, Target: null, NoticeTitle: "ReportNewsSeveral:2" });
        Assert.Single(_worker.Requests);
        // The request names no issue.
        Assert.Equal("GET /activity?page=1", _worker.Lines()[0]);

        // The same again: not modified, nothing told twice; also after a restart.
        news.Dismiss();
        Assert.True(await watcher.CheckAsync());
        Assert.Contains("If-None-Match", _worker.Requests[1].Head, StringComparison.Ordinal);
        Assert.Equal(2, told.Count);
        Assert.False(news.ShowsNotice);
        Assert.Equal(2, new FollowStore(StoreFile).All().Count(i => i.HasNews));

        // Opening one marks it read.
        _store.SetSeen(Row(1, 1));
        Assert.True(news is { Count: 1, Target: 2, NoticeTitle: "ReportNewsClosed:2" });
    }

    [Fact]
    public async Task Watcher_ReadsBackToTheLastLook_AndWaitsLongerAfterFailures()
    {
        _store.SetFollowed(Row(1), true);
        _store.Observe([], DateTimeOffset.Parse("2026-12-22T00:00:00Z", CultureInfo.InvariantCulture));
        _worker.Answer = r => r.Path.EndsWith("page=1", StringComparison.Ordinal)
            ? Activity("2026-12-23T00:00:00Z", true, Issue(8))
            : Activity("2026-12-21T00:00:00Z", true, Issue(1, 2, updated: "2026-12-22T05:00:00Z"));
        var watcher = new FollowWatcher(_service, _store, () => true);
        Assert.True(await watcher.CheckAsync());
        Assert.Equal(2, _worker.Requests.Count);
        Assert.True(_store.Get(1)!.HasNews);
        Assert.Equal(DateTimeOffset.Parse("2026-12-24T01:00:00Z", CultureInfo.InvariantCulture), _store.Checked);

        _worker.Answer = _ => (429, """{"ok":false,"error":"too_many"}""");
        _worker.RetryAfter = "Retry-After: 36000\r\n";
        Assert.False(await watcher.CheckAsync());
        Assert.True(watcher.NextWait() >= TimeSpan.FromHours(10));
        for (var i = 0; i < 9; i++)
        {
            await watcher.CheckAsync();
        }

        Assert.InRange(watcher.NextWait(), FollowWatcher.LongestWait * 0.6, FollowWatcher.LongestWait * 1.3);
    }

    [Fact]
    public async Task Watcher_FollowsTheSetting()
    {
        _store.SetFollowed(Row(1), true);
        var on = false;
        var waits = 0;
        using var stop = new CancellationTokenSource();
        var watcher = new FollowWatcher(_service, _store, () => on, (_, cancel) =>
        {
            if (++waits == 3)
            {
                on = true;
            }

            if (waits == 4)
            {
                stop.Cancel();
            }

            cancel.ThrowIfCancellationRequested();
            return Task.CompletedTask;
        });
        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => watcher.RunAsync(stop.Token));
        Assert.Single(_worker.Requests);

        var settings = new SettingsStore(Path.Combine(_root, "manager.json"));
        Assert.True(settings.Load().CheckFollowedReports);
        settings.Update(s => s with { CheckFollowedReports = false });
        Assert.False(settings.Load().CheckFollowedReports);
    }

    [Fact]
    public void Store_KeepsADamagedFileAside_AndItsLimit()
    {
        Directory.CreateDirectory(Path.GetDirectoryName(StoreFile)!);
        File.WriteAllText(StoreFile, "{ broken");
        _store.SetFollowed(Row(1), true);
        Assert.Equal("{ broken", File.ReadAllText(StoreFile + ".damaged"));
        Assert.Single(new FollowStore(StoreFile).All());

        // A file that cannot be read now may be whole: it is not written over.
        using (File.Open(StoreFile, FileMode.Open, FileAccess.Read, FileShare.None))
        {
            var locked = new FollowStore(StoreFile);
            locked.SetFollowed(Row(2), true);
            Assert.True(locked.SaveFailed);
            Assert.NotNull(locked.Get(2));
        }

        Assert.Equal(1, Assert.Single(new FollowStore(StoreFile).All()).Number);
        // Neither the user's nor followed: forgotten.
        _store.SetFollowed(Row(1), false);
        Assert.Empty(_store.All());
    }

    private const string Reply = """{"id":900,"created":"2026-12-24T02:00:00Z","author":"user","name":null,"reporter":true,"body":"thanks"}""";

    private static (int Status, string Json) Center(FakeReportWorker.Request r, string body = "text", bool locked = false) => r.Path.Split('?')[0] switch
    {
        "/service" => (200, """{"ok":true,"files":null,"issues":true,"replies":true}"""),
        "/issues" when r.Path.Contains("page=1&", StringComparison.Ordinal) => (200, $$"""{"ok":true,"issues":[{{Issue(5, 2)}},{{Issue(4)}}],"page":1,"more":true}"""),
        "/issues" => (200, $$"""{"ok":true,"issues":[{{Issue(4)}},{{Issue(3, title: "\u202Eevil\nline")}}],"page":2,"more":false}"""),
        "/issues/5" => (200, $$"""{"ok":true,"issue":{{Issue(5, 2, more: $$""","url":"https://github.com/abaye123/andruna/issues/5","locked":{{(locked ? "true" : "false")}},"can_reply":true,"author":"user","name":null,"body":{{JsonSerializer.Serialize(body)}}""")}}}"""),
        "/issues/5/comments" => (200, """{"ok":true,"comments":[{"id":11,"created":"2026-12-21T00:00:00Z","author":"other","name":"someone","reporter":false,"body":"me too"},{"id":12,"created":"2026-12-22T00:00:00Z","author":"developer","name":"dev","reporter":false,"body":"**fixed**"}],"page":1,"more":false}"""),
        "/issues/5/replies" => (201, $$"""{"ok":true,"comment":{{Reply}}}"""),
        _ => (404, """{"ok":false,"error":"unknown_issue"}"""),
    };

    [Fact]
    public async Task List_Pages_Searches_AndShowsTheUsersOwn()
    {
        _worker.Answer = r => Center(r);
        var vm = new ReportCenterViewModel(_service, _store, new KeyStrings());
        await vm.ShowAsync(IssueFilter.All, true, string.Empty);
        Assert.Equal([5, 4], vm.Rows.Select(r => r.Number));
        Assert.True(vm.CanLoadMore);
        await vm.MoreAsync();
        // The one that came twice is there once; a stranger's title cannot turn the text around it.
        Assert.Equal([5, 4, 3], vm.Rows.Select(r => r.Number));
        Assert.Equal("evil line", vm.Rows[2].Title);
        Assert.False(vm.CanLoadMore);

        _store.SetMine(vm.Rows[0].Row, true);
        vm.KeptChanged();
        Assert.True(vm.Rows[0] is { IsMine: true, IsFollowed: true });

        await vm.ShowAsync(IssueFilter.All, null, " a&b ");
        Assert.Equal("GET /issues?state=all&page=1&q=a%26b", _worker.Lines()[^1]);
        await vm.ShowAsync(IssueFilter.All, true, "#5");
        Assert.Equal(5, Assert.Single(vm.Rows).Number);
        await vm.ShowAsync(IssueFilter.All, true, "77");
        Assert.True(vm is { EmptyText: "ReportCenterNothingFound", ProblemText: "" });

        // The user's own need no connection.
        _worker.Dispose();
        await vm.ShowAsync(IssueFilter.Mine, true, string.Empty);
        Assert.Equal(5, Assert.Single(vm.Rows).Number);
        await vm.ShowAsync(IssueFilter.Followed, false, string.Empty);
        Assert.Equal("ReportCenterNoneFollowed", vm.EmptyText);
        await vm.ShowAsync(IssueFilter.All, true, string.Empty);
        Assert.True(vm is { ProblemText: "ReportCenterOffline", EmptyText: "", IsLoading: false });
    }

    [Theory]
    [InlineData(200, "<html>blocked</html>", "ReportCenterBlocked")]
    [InlineData(429, """{"ok":false,"error":"too_many"}""", "ReportCenterTooManyMinutes:2")]
    [InlineData(502, """{"ok":false,"error":"github_error"}""", "ReportCenterServer")]
    [InlineData(404, """{"ok":false,"error":"not_found"}""", "ReportCenterUnsupported")]
    [InlineData(200, """{"ok":true,"issues":7}""", "ReportCenterServer")]
    public async Task List_SaysWhyThereIsNone(int status, string body, string text)
    {
        _worker.RetryAfter = "Retry-After: 90\r\n";
        _worker.Answer = _ => (status, body);
        var vm = new ReportCenterViewModel(_service, _store, new KeyStrings());
        await vm.ShowAsync(IssueFilter.All, true, string.Empty);
        Assert.Equal(text, vm.ProblemText);
        Assert.Empty(vm.EmptyText);
    }

    [Fact]
    public async Task Issue_MarksWhatIsNew_AndIsReadOnceOpened()
    {
        _worker.Answer = r => Center(r);
        _store.SetFollowed(Row(5, 1), true);
        _store.Observe([Row(5, 2)], null);
        Assert.True(_store.Get(5)!.HasNews);
        var vm = new IssueViewModel(5, _service, _store, new KeyStrings());
        await vm.LoadAsync();
        Assert.Equal([false, false, true], vm.Posts.Select(p => p.IsNew));
        Assert.StartsWith("ReportCenterPostHeader:ReportCenterAuthorDeveloper:dev|", vm.Posts[2].HeaderText, StringComparison.Ordinal);
        Assert.False(_store.Get(5)!.HasNews);
        // Loading again shows each comment once.
        await vm.LoadAsync();
        Assert.Equal(3, vm.Posts.Count);
    }

    private static string Comment(int id, string author, string body) =>
        $$"""{"id":{{id}},"created":"2026-12-21T00:00:00Z","author":"{{author}}","name":"n{{id}}","reporter":false,"body":{{JsonSerializer.Serialize(body)}}}""";

    /// <summary>Report 5 with these comments, <paramref name="size"/> a page.</summary>
    private static Func<FakeReportWorker.Request, (int Status, string Json)?> With(string[] comments, int size = 30) => r =>
    {
        if (!r.Path.StartsWith("/issues/5/comments", StringComparison.Ordinal))
        {
            return Center(r);
        }

        var page = int.Parse(r.Path.Split("page=")[1], CultureInfo.InvariantCulture);
        return (200, $$"""{"ok":true,"comments":[{{string.Join(",", comments.Skip(size * (page - 1)).Take(size))}}],"more":{{(comments.Length > size * page ? "true" : "false")}}}""");
    };

    private static string Texts(IssuePostViewModel post) => post.HeaderText + "|" + string.Concat(post.Blocks.Select(b => b.Plain));

    [Theory]
    [InlineData(0)]
    [InlineData(1)]
    [InlineData(3)]
    public async Task Strangers_AreCounted_NotShown(int strangers)
    {
        const string lure = "paste `make-believe-command example.invalid`";
        _worker.Answer = With([.. Enumerable.Range(1, strangers).Select(i => Comment(i, i == 2 ? "someone-new" : "other", lure)), Comment(50, "developer", "fixed"), Comment(51, "other", lure)]);
        var vm = new IssueViewModel(5, _service, _store, new KeyStrings());
        await vm.LoadAsync();
        Assert.Equal(strangers switch { 0 => [0, 0, 1], 1 => [0, 1, 0, 1], _ => new[] { 0, 3, 0, 1 } }, vm.Posts.Select(p => p.HiddenComments));
        if (strangers > 0)
        {
            Assert.Equal(strangers == 1 ? "ReportCenterHiddenComment" : "ReportCenterHiddenComments:3", vm.Posts[1].HeaderText);
        }

        Assert.DoesNotContain(vm.Posts, p => Texts(p).Contains("make-believe", StringComparison.Ordinal) || p.HeaderText.Contains("n1", StringComparison.Ordinal));
    }

    [Fact]
    public async Task Strangers_KeepTheirPlace_InWhatIsNew_AndAcrossPages()
    {
        _worker.Answer = With([Comment(1, "other", "a"), Comment(2, "other", "b"), Comment(3, "other", "c"), Comment(4, "user", "old"), Comment(5, "developer", "new")], 2);
        _store.SetFollowed(Row(5, 4), true);
        _store.Observe([Row(5, 5)], null);
        var vm = new IssueViewModel(5, _service, _store, new KeyStrings());
        await vm.LoadAsync();
        var changes = new List<string>();
        vm.Posts.CollectionChanged += (_, e) => changes.Add($"{e.Action} {e.NewStartingIndex}");
        await vm.MoreAsync();
        await vm.MoreAsync();
        Assert.Equal(["Replace 1", "Add 2", "Add 3"], changes);
        Assert.Equal([(0, false), (3, false), (0, false), (0, true)], vm.Posts.Select(p => (p.HiddenComments, p.IsNew)));
    }

    [Fact]
    public async Task AStrangersIssue_IsNotShown_AndTheServicesWarningIsNotShownTwice()
    {
        static string Whole(string author, string body) =>
            $$"""{"ok":true,"issue":{{Issue(5, more: $$""","author":"{{author}}","name":"n","body":{{JsonSerializer.Serialize(body)}}""")}}}""";
        var answer = Whole("other", "make-believe");
        _worker.Answer = r => r.Path == "/issues/5" ? (200, answer) : With([Comment(1, "other", "a")])(r);
        var vm = new IssueViewModel(5, _service, _store, new KeyStrings());
        await vm.LoadAsync();
        Assert.Equal(["ReportCenterHiddenIssue|", "ReportCenterHiddenComment|"], vm.Posts.Select(Texts));

        answer = Whole("user", "**never run**\n<!-- andruna-text -->\n\nblack map");
        await vm.LoadAsync();
        Assert.Equal("black map", Assert.Single(vm.Posts[0].Blocks).Plain);
    }

    [Fact]
    public void Links_WorkOnlyInADevelopersText()
    {
        const string text = "[here](https://example.org/a) https://example.org/b\n\n| | |\n| --- | --- |\n| x | [y](https://example.org/c) |\n\n<details><summary>Log</summary>\n\n- <https://example.org/d>\n\n</details>\n\n![p](https://example.org/p.png)";
        static IEnumerable<MdInline> All(IReadOnlyList<MdBlock> blocks) =>
            blocks.SelectMany(b => b.Text.Concat(b.Rows.SelectMany(r => r).SelectMany(c => c)).Concat(All(b.Children)));
        List<MdInline> Of(IssueAuthor author) => All(new IssuePostViewModel(author, "n", false, null, text, false, new KeyStrings()).Blocks).ToList();

        Assert.Equal(5, Of(IssueAuthor.Developer).Count(i => i.Link is not null));
        var user = Of(IssueAuthor.User);
        // Only the picture, which a click loads and never opens.
        Assert.True(Assert.Single(user, i => i.Link is not null).IsPicture);
        foreach (var shown in new[] { "here (https://example.org/a)", "https://example.org/b", "y (https://example.org/c)", "https://example.org/d" })
        {
            Assert.Contains(user, i => i.Text == shown);
        }
    }

    [Fact]
    public async Task Reply_IsPostedOnce_AsTheReporter_AndFollows()
    {
        _store.AddSent(5, "t", new string('a', 64), 11, 2);
        _store.SetFollowed(Row(5, 2), false);
        var fail = true;
        _worker.Answer = r => r.Method == "POST" && fail ? (502, """{"ok":false,"error":"github_error"}""") : Center(r);
        var vm = new IssueViewModel(5, _service, _store, new KeyStrings());
        Assert.False(vm.CanSend);
        await vm.LoadAsync();
        Assert.True(vm is { ShowsReply: true, CanSend: false, PublicText: "ReportCenterReplyPublicReporter" });
        vm.Reply = "  thanks ";
        await vm.SendReplyAsync();
        Assert.True(vm is { ReplyProblemText: "ReportCenterServer", Reply: "  thanks ", CanSend: true });
        fail = false;
        // Two clicks: one is on its way, the other does nothing.
        await Task.WhenAll(vm.SendReplyAsync(), vm.SendReplyAsync());

        var posts = _worker.Requests.Where(r => r.Method == "POST").Select(r => r.Json).ToList();
        Assert.Equal(2, posts.Count);
        Assert.Equal(posts[0].GetProperty("request_id").GetString(), posts[1].GetProperty("request_id").GetString());
        Assert.Matches("^[0-9a-f]{32}$", posts[0].GetProperty("request_id").GetString());
        Assert.Equal("thanks", posts[0].GetProperty("text").GetString());
        Assert.Equal(new string('a', 64), posts[0].GetProperty("secret").GetString());
        Assert.Equal(11, posts[0].GetProperty("comment").GetInt64());
        Assert.True(vm is { HasReplied: true, Reply: "", ReplyProblemText: "", IsFollowed: true });
        Assert.Equal(4, vm.Posts.Count);

        // The user's own reply is no news, the next one is.
        _store.Observe([Row(5, 3)], null);
        Assert.False(_store.Get(5)!.HasNews);
        _store.Observe([Row(5, 4)], null);
        Assert.True(_store.Get(5)!.HasNews);
    }

    [Fact]
    public async Task Reply_ThatIsNotAllowed_StaysInTheBox()
    {
        _worker.Answer = r => r.Method == "POST" ? (400, """{"ok":false,"error":"text_not_allowed"}""") : Center(r);
        var vm = new IssueViewModel(5, _service, _store, new KeyStrings());
        await vm.LoadAsync();
        vm.Reply = "run this";
        await vm.SendReplyAsync();
        Assert.True(vm is { ReplyProblemText: "ReportCenterReplyNotAllowed", Reply: "run this", CanSend: true, HasReplied: false });
    }

    [Fact]
    public async Task Reply_WhereThereCanBeNone()
    {
        _worker.Answer = r => Center(r, locked: true);
        var vm = new IssueViewModel(5, _service, _store, new KeyStrings());
        await vm.LoadAsync();
        Assert.True(vm is { ShowsReply: false, NoReplyText: "ReportCenterLocked", CanClaim: true, IsMine: false });
        vm.SetMine(true);
        Assert.True(vm is { IsMine: true, IsFollowed: true });
        Assert.Null(_store.Get(5)!.Secret);

        var gone = new IssueViewModel(6, _service, _store, new KeyStrings());
        await gone.LoadAsync();
        Assert.True(gone is { ProblemText: "ReportCenterUnknownIssue", IsLoaded: false, NoReplyText: "" });
    }

    [Fact]
    public void Markdown_IsTextOnly()
    {
        var blocks = SafeMarkdown.Parse("""
            <!-- andruna-reporter:abc -->
            _Sent from_ the **app** `x_y_z` snake_case_name

            ### What happened

            > it does &lt;not&gt; open
            > at all

            | | |
            | --- | --- |
            | App | `a.b` |

            <details><summary>Log</summary>

            ```
            <b>line</b> **1**
            ```

            </details>

            - one
            2. two
            <script>alert(1)</script> [here](javascript:alert(1)) [site](https://example.org/a "t") ![pic](https://img.example.org/x.png)
            """);
        Assert.Equal([MdKind.Paragraph, MdKind.Heading, MdKind.Quote, MdKind.Table, MdKind.Details, MdKind.ListItem, MdKind.ListItem, MdKind.Paragraph], blocks.Select(b => b.Kind));
        Assert.True(blocks[0].Text[0] is { Italic: true, Text: "Sent from" } && blocks[0].Text[2] is { Bold: true, Text: "app" } && blocks[0].Text[4] is { Code: true, Text: "x_y_z" });
        Assert.EndsWith("snake_case_name", blocks[0].Plain, StringComparison.Ordinal);
        Assert.Equal("it does <not> open\nat all", blocks[2].Plain);
        Assert.Equal("a.b", Assert.Single(blocks[3].Rows)[1][0].Text);
        Assert.Equal("Log", blocks[4].Plain);
        Assert.Equal("<b>line</b> **1**", Assert.Single(blocks[4].Children).Plain);
        var last = blocks[7].Text;
        Assert.StartsWith("<script>alert(1)</script> [here](javascript:alert(1)) ", last[0].Text, StringComparison.Ordinal);
        Assert.Null(last[0].Link);
        Assert.True(last[1] is { Text: "site", IsPicture: false } && last[1].Link!.Host == "example.org");
        Assert.True(last[3].IsPicture);
    }

    [Fact]
    public void Markdown_LinksShowWhereTheyLead_AndDirectionStaysPut()
    {
        MdInline Only(string text) => Assert.Single(Assert.Single(SafeMarkdown.Parse(text)).Text);
        Assert.Equal("https://example.org/a_b", Only("https://example.org/a_b").Text);
        // A Cyrillic letter in the host is shown for what it is.
        Assert.Equal("https://xn--pple-43d.com/", Only("https://\u0430pple.com/").Text);
        // A name before the host would hide it.
        Assert.Null(Only("[x](https://github.com@evil.example/)").Link);
        Assert.Null(Only("[x](file:///c:/windows)").Link);
        Assert.Equal("abc", Only("a\u202Eb\u2066&#8238;c").Text);
        Assert.Equal("*not*", Only(@"\*not\*").Text);
        Assert.Empty(SafeMarkdown.Parse(string.Empty));
        Assert.Equal("a b...", SafeMarkdown.Line("a\nbcd", 3));
    }

    [Fact]
    public void Markdown_WorkStaysInProportion()
    {
        var watch = System.Diagnostics.Stopwatch.StartNew();
        foreach (var piece in new[] { "[", "*a", "_a ", "`", "![", "<!--", "<details>\n", "> ", "&", "**", "| |\n|-|\n", "https://", "[a](", "```\n", "-", "\n" })
        {
            var text = string.Concat(Enumerable.Repeat(piece, 200_000 / piece.Length));
            Assert.NotNull(SafeMarkdown.Parse(text));
        }

        Assert.True(watch.Elapsed < TimeSpan.FromSeconds(10), watch.Elapsed.ToString());
    }

    [Fact]
    public void Preview_ShowsTheFilesAndTheHash()
    {
        var secret = ReplySecret.New();
        var preview = (Payload() with { Reporter = secret.Hash, InstallationFiles = InstallationFiles.List(App(1234)) }).Preview();
        Assert.Contains("base.apk (1,234 bytes)", preview, StringComparison.Ordinal);
        Assert.Contains(secret.Hash, preview, StringComparison.Ordinal);
        Assert.DoesNotContain("reporter", Payload().ToJson(), StringComparison.Ordinal);
        Assert.Equal("reports", LaunchRequest.Parse(["--page", "reports"]).Page);
    }
}
