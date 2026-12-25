using System.Net;
using System.Net.Http.Headers;
using System.Security.Authentication;
using System.Text;
using System.Text.Json;
using Andruna.Manager.Core.Diagnostics;
using Microsoft.Win32.SafeHandles;

namespace Andruna.Manager.Core.Reports;

/// <summary>What the report service can do; an older one, which does not know the question, can do nothing of it.</summary>
public sealed record ServiceOffer(FilesOffer? Files, bool Issues, bool Replies)
{
    public static ServiceOffer None { get; } = new(null, false, false);
}

/// <summary>Who wrote an issue or a comment.</summary>
public enum IssueAuthor
{
    /// <summary>A user of Andruna, through the program; without a name.</summary>
    User,

    /// <summary>Someone who works on Andruna, on GitHub.</summary>
    Developer,

    /// <summary>Anyone else on GitHub: what they wrote is not shown.</summary>
    Other,
}

/// <summary>An issue as the list shows it. Its title is a stranger's text.</summary>
public sealed record IssueRow(int Number, string Title, bool Open, int Comments, DateTimeOffset? Updated)
{
    public DateTimeOffset? Created { get; init; }

    /// <summary>It was sent from the program (not opened on GitHub).</summary>
    public bool FromApp { get; init; }
}

/// <summary>One issue with its text, which is a stranger's Markdown.</summary>
public sealed record IssueText(IssueRow Row, Uri? Url, bool Locked, bool CanReply, IssueAuthor Author, string? Name, string Body);

public sealed record IssueComment(long Id, DateTimeOffset? Created, IssueAuthor Author, string? Name, bool Reporter, string Body);

public sealed record IssuePage(IReadOnlyList<IssueRow> Issues, bool More);

public sealed record CommentPage(IReadOnlyList<IssueComment> Comments, bool More);

/// <summary>The issues that changed last; <see cref="Oldest"/> is how far back the page goes.</summary>
public sealed record ActivityPage(IReadOnlyList<IssueRow> Issues, DateTimeOffset? Oldest, bool More);

/// <summary>What of an upload is at the service: per file whether it is whole, and the parts that are there.</summary>
public sealed record UploadState(bool Finished, IReadOnlyList<(bool Stored, IReadOnlySet<int> Parts)> Files);

/// <summary>The answer to a request: a value, "not changed", or why there is none.</summary>
public sealed record ServiceAnswer<T>(SendFailure Failure, T? Value = default, string? Error = null, int? Status = null)
    where T : class
{
    public bool Ok => Failure == SendFailure.None;

    public bool NotModified { get; init; }

    public string? ETag { get; init; }

    /// <summary>How long the service asks to wait.</summary>
    public TimeSpan? RetryAfter { get; init; }

    /// <summary>The issue is not there (deleted, or never was).</summary>
    public bool IsUnknownIssue => Error == "unknown_issue";

    /// <summary>The service is older than this request.</summary>
    public bool IsUnsupported => Error is "not_found" or "not_configured";
}

/// <summary>
/// The report service's newer requests (services/report-worker, ADR 0266):
/// reading the public issues, replies, and the upload of installation files.
/// Certificates are checked by Windows as for every program, so a content
/// filter that is trusted on this PC works.
/// </summary>
public sealed class ReportService(HttpClient http, ReportEndpointConfig endpoint, TimeSpan? timeout = null)
{
    private const int MaxAnswer = 4 << 20;
    private readonly TimeSpan _timeout = timeout ?? ReportClient.DefaultTimeout;

    /// <summary>How long a part of a file may stand still, whatever its speed, before it is sent again.</summary>
    public TimeSpan PartStall { get; init; } = TimeSpan.FromSeconds(60);

    public Task<ServiceAnswer<ServiceOffer>> OfferAsync(CancellationToken cancel = default) => GetAsync("service", root =>
    {
        var files = root.TryGetProperty("files", out var f) && f.ValueKind == JsonValueKind.Object
            && Number(f, "max_bytes") is > 0 and var bytes && Number(f, "max_files") is > 0 and var count
            && Number(f, "part_bytes") is >= 1 << 16 and <= 64 << 20 and var part && Number(f, "days") is > 0 and var days
                ? new FilesOffer(bytes, (int)Math.Min(count, 1000), (int)part, (int)Math.Min(days, 10_000)) : null;
        return new ServiceOffer(files, True(root, "issues"), True(root, "replies"));
    }, null, cancel);

    /// <summary>One page of issues, the last changed first; <paramref name="open"/> null: all.</summary>
    public Task<ServiceAnswer<IssuePage>> IssuesAsync(bool? open, string search, int page, CancellationToken cancel = default)
    {
        var state = open switch { true => "open", false => "closed", null => "all" };
        return GetAsync($"issues?state={state}&page={page}&q={Uri.EscapeDataString(search)}", root => new IssuePage(Rows(root), True(root, "more")), null, cancel);
    }

    public Task<ServiceAnswer<IssueText>> IssueAsync(int number, CancellationToken cancel = default) => GetAsync($"issues/{number}", root =>
    {
        var i = root.GetProperty("issue");
        return Row(i) is { } row && row.Number == number
            ? new IssueText(row, Uri.TryCreate(Text(i, "url"), UriKind.Absolute, out var url) && url.Scheme == Uri.UriSchemeHttps ? url : null,
                True(i, "locked"), True(i, "can_reply"), Author(i), Text(i, "name"), WithoutWarning(Text(i, "body") ?? string.Empty))
            : null;
    }, null, cancel);

    public Task<ServiceAnswer<CommentPage>> CommentsAsync(int number, int page, CancellationToken cancel = default) => GetAsync(
        $"issues/{number}/comments?page={page}",
        root => new CommentPage(root.GetProperty("comments").EnumerateArray().Select(Comment).OfType<IssueComment>().ToList(), True(root, "more")),
        null,
        cancel);

    /// <summary>The issues that changed last, the same answer for everybody: the service does not learn which ones the user follows.</summary>
    public Task<ServiceAnswer<ActivityPage>> ActivityAsync(int page, string? etag, CancellationToken cancel = default) => GetAsync(
        $"activity?page={page}", root => new ActivityPage(Rows(root), Time(root, "oldest"), True(root, "more")), etag, cancel);

    /// <summary>
    /// Posts a public reply without a name. <paramref name="requestId"/> (32
    /// hex digits) stays the same when the reply is sent again after a
    /// failure: it is posted once. <paramref name="secret"/> proves that the
    /// report is the user's.
    /// </summary>
    public Task<ServiceAnswer<IssueComment>> ReplyAsync(int number, string requestId, string text, string? secret, long? comment, CancellationToken cancel = default)
    {
        var json = JsonSerializer.Serialize(new Dictionary<string, object?> { ["request_id"] = requestId, ["text"] = text, ["secret"] = secret, ["comment"] = comment });
        return AskAsync(HttpMethod.Post, $"issues/{number}/replies", new StringContent(json, Encoding.UTF8, "application/json"), root => Comment(root.GetProperty("comment")), null, _timeout, cancel);
    }

    public Task<ServiceAnswer<UploadState>> UploadStateAsync(string ticket, CancellationToken cancel = default) => GetAsync("files?ticket=" + ticket, root =>
        new UploadState(True(root, "finished"), root.GetProperty("files").EnumerateArray()
            .Select(f => (True(f, "stored"), (IReadOnlySet<int>)f.GetProperty("parts").EnumerateArray().Select(p => p.GetInt32()).ToHashSet())).ToList()), null, cancel);

    /// <summary>Sends one part of a file; <paramref name="progress"/> gets the bytes of it that are on their way.</summary>
    public async Task<ServiceAnswer<object>> PartAsync(string ticket, int file, int part, SafeFileHandle handle, long offset, int length, Action<int>? progress, CancellationToken cancel = default)
    {
        using var stall = CancellationTokenSource.CreateLinkedTokenSource(cancel);
        stall.CancelAfter(PartStall);
        using var content = new FilePartContent(handle, offset, length, sent =>
        {
            stall.CancelAfter(PartStall);
            progress?.Invoke(sent);
        });
        try
        {
            return await AskAsync(HttpMethod.Put, $"files/{file}/{part}?ticket={ticket}", content, _ => new object(), null, Timeout.InfiniteTimeSpan, stall.Token).ConfigureAwait(false);
        }
        catch (OperationCanceledException) when (!cancel.IsCancellationRequested)
        {
            return new ServiceAnswer<object>(SendFailure.Timeout);
        }
    }

    /// <summary>
    /// Ends the upload; which files arrived whole. While one is missing the
    /// answer is the error "incomplete", unless <paramref name="partial"/>
    /// gives up on the rest.
    /// </summary>
    public Task<ServiceAnswer<IReadOnlyList<bool>>> FinishUploadAsync(string ticket, bool partial, CancellationToken cancel = default) => AskAsync(
        HttpMethod.Post, $"files/finish?ticket={ticket}{(partial ? "&partial=1" : string.Empty)}", null,
        root => (IReadOnlyList<bool>)root.GetProperty("files").EnumerateArray().Select(f => f.ValueKind == JsonValueKind.True).ToList(),
        null, TimeSpan.FromMinutes(2), cancel);

    /// <summary>Gives the upload up: the service deletes what it has of it.</summary>
    /// <returns>False in the list's one element when it had ended before.</returns>
    public Task<ServiceAnswer<IReadOnlyList<bool>>> CancelUploadAsync(string ticket, CancellationToken cancel = default) =>
        AskAsync(HttpMethod.Delete, "files?ticket=" + ticket, null, root => (IReadOnlyList<bool>)[True(root, "cancelled")], null, TimeSpan.FromSeconds(10), cancel);

    private Task<ServiceAnswer<T>> GetAsync<T>(string path, Func<JsonElement, T?> read, string? etag, CancellationToken cancel)
        where T : class => AskAsync(HttpMethod.Get, path, null, read, etag, _timeout, cancel);

    private async Task<ServiceAnswer<T>> AskAsync<T>(HttpMethod method, string path, HttpContent? content, Func<JsonElement, T?> read, string? etag, TimeSpan timeout, CancellationToken cancel)
        where T : class
    {
        using var timer = CancellationTokenSource.CreateLinkedTokenSource(cancel);
        timer.CancelAfter(timeout);
        using var request = new HttpRequestMessage(method, new Uri(endpoint.BaseUri, path)) { Content = content };
        request.Headers.Add("X-Report-Key", endpoint.Key);
        request.Headers.Accept.Add(new MediaTypeWithQualityHeaderValue("application/json"));
        if (etag is not null)
        {
            request.Headers.TryAddWithoutValidation("If-None-Match", etag);
        }

        try
        {
            using var response = await http.SendAsync(request, HttpCompletionOption.ResponseHeadersRead, timer.Token).ConfigureAwait(false);
            if (response.StatusCode == HttpStatusCode.NotModified && etag is not null)
            {
                return new ServiceAnswer<T>(SendFailure.None, Status: 304) { NotModified = true, ETag = etag };
            }

            await response.Content.LoadIntoBufferAsync(MaxAnswer, timer.Token).ConfigureAwait(false);
            var text = await response.Content.ReadAsStringAsync(timer.Token).ConfigureAwait(false);
            return Interpret((int)response.StatusCode, text, read) with
            {
                ETag = response.Headers.ETag?.ToString(),
                RetryAfter = response.Headers.RetryAfter?.Delta,
            };
        }
        catch (OperationCanceledException) when (!cancel.IsCancellationRequested)
        {
            return new ServiceAnswer<T>(SendFailure.Timeout);
        }
        catch (HttpRequestException e) when (e.InnerException is AuthenticationException || e.HttpRequestError == HttpRequestError.SecureConnectionError)
        {
            return new ServiceAnswer<T>(SendFailure.Blocked, Error: "tls");
        }
        catch (HttpRequestException e) when (e.InnerException is FileReadException unreadable)
        {
            throw unreadable;
        }
        catch (HttpRequestException e)
        {
            return new ServiceAnswer<T>(SendFailure.Network, Error: e.HttpRequestError.ToString());
        }
        catch (IOException e) when (e is not FileReadException)
        {
            // Cut while the request or the answer was on its way.
            return new ServiceAnswer<T>(SendFailure.Network, Error: "cut");
        }
    }

    private static ServiceAnswer<T> Interpret<T>(int status, string text, Func<JsonElement, T?> read)
        where T : class
    {
        try
        {
            using var doc = JsonDocument.Parse(text);
            var root = doc.RootElement;
            if (root.ValueKind != JsonValueKind.Object || !root.TryGetProperty("ok", out var ok) || ok.ValueKind is not (JsonValueKind.True or JsonValueKind.False))
            {
                return new ServiceAnswer<T>(SendFailure.Blocked, Error: "not_json", Status: status);
            }

            if (status is >= 200 and < 300 && ok.ValueKind == JsonValueKind.True)
            {
                return read(root) is { } value
                    ? new ServiceAnswer<T>(SendFailure.None, value, Status: status)
                    : new ServiceAnswer<T>(SendFailure.Server, Error: "bad_answer", Status: status);
            }

            return new ServiceAnswer<T>(ReportClient.FailureOf(status), Error: Text(root, "error"), Status: status);
        }
        catch (JsonException)
        {
            return new ServiceAnswer<T>(SendFailure.Blocked, Error: "not_json", Status: status);
        }
        catch (Exception e) when (e is KeyNotFoundException or InvalidOperationException or FormatException)
        {
            // The service's form of answer, but not one this program knows.
            return new ServiceAnswer<T>(SendFailure.Server, Error: "bad_answer", Status: status);
        }
    }

    private static List<IssueRow> Rows(JsonElement root) =>
        root.GetProperty("issues").EnumerateArray().Select(Row).OfType<IssueRow>().ToList();

    private static IssueRow? Row(JsonElement i) =>
        Number(i, "number") is > 0 and <= int.MaxValue and var n
            ? new IssueRow((int)n, Text(i, "title") ?? string.Empty, Text(i, "state") != "closed", (int)Math.Clamp(Number(i, "comments") ?? 0, 0, int.MaxValue), Time(i, "updated"))
            {
                Created = Time(i, "created"),
                FromApp = True(i, "from_app"),
            }
            : null;

    private static IssueComment? Comment(JsonElement c) => Number(c, "id") is > 0 and var id
        ? new IssueComment(id, Time(c, "created"), Author(c), Text(c, "name"), True(c, "reporter"), Text(c, "body") ?? string.Empty)
        : null;

    /// <summary>
    /// The service starts each issue's text with a warning, for versions that
    /// have none of their own. This one has (ReportCenterWarning), in the
    /// user's language.
    /// </summary>
    private static string WithoutWarning(string body)
    {
        const string end = "<!-- andruna-text -->";
        var at = body.IndexOf(end, StringComparison.Ordinal);
        return at < 0 ? body : body[(at + end.Length)..].TrimStart('\n');
    }

    private static IssueAuthor Author(JsonElement e) => Text(e, "author") switch
    {
        "user" => IssueAuthor.User,
        "developer" => IssueAuthor.Developer,
        _ => IssueAuthor.Other,
    };

    private static string? Text(JsonElement e, string name) =>
        e.TryGetProperty(name, out var v) && v.ValueKind == JsonValueKind.String ? v.GetString() : null;

    private static bool True(JsonElement e, string name) => e.TryGetProperty(name, out var v) && v.ValueKind == JsonValueKind.True;

    private static long? Number(JsonElement e, string name) =>
        e.TryGetProperty(name, out var v) && v.ValueKind == JsonValueKind.Number && v.TryGetInt64(out var n) ? n : null;

    private static DateTimeOffset? Time(JsonElement e, string name) =>
        e.TryGetProperty(name, out var v) && v.ValueKind == JsonValueKind.String && v.TryGetDateTimeOffset(out var t) ? t : null;
}

/// <summary>A file of the user could not be read while it was sent: not a fault of the connection.</summary>
public sealed class FileReadException(string message, Exception? inner = null) : IOException(message, inner);

/// <summary>A piece of an open file as the body of a request; tells how much of it went out.</summary>
internal sealed class FilePartContent : HttpContent
{
    private readonly SafeFileHandle _handle;
    private readonly long _offset;
    private readonly int _length;
    private readonly Action<int> _sent;

    public FilePartContent(SafeFileHandle handle, long offset, int length, Action<int> sent)
    {
        (_handle, _offset, _length, _sent) = (handle, offset, length, sent);
        Headers.ContentType = new MediaTypeHeaderValue("application/octet-stream");
        Headers.ContentLength = length;
    }

    protected override bool TryComputeLength(out long length)
    {
        length = _length;
        return true;
    }

    protected override Task SerializeToStreamAsync(Stream stream, TransportContext? context) => SerializeToStreamAsync(stream, context, CancellationToken.None);

    protected override async Task SerializeToStreamAsync(Stream stream, TransportContext? context, CancellationToken cancellationToken)
    {
        var buffer = new byte[1 << 16];
        for (var done = 0; done < _length;)
        {
            int n;
            try
            {
                n = await RandomAccess.ReadAsync(_handle, buffer.AsMemory(0, Math.Min(buffer.Length, _length - done)), _offset + done, cancellationToken).ConfigureAwait(false);
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException or ObjectDisposedException)
            {
                throw new FileReadException(e.Message, e);
            }

            if (n == 0)
            {
                throw new FileReadException("the file is shorter than it was");
            }

            await stream.WriteAsync(buffer.AsMemory(0, n), cancellationToken).ConfigureAwait(false);
            done += n;
            _sent(done);
        }
    }
}

/// <summary>Bytes as the body of a request; tells how much of them went out.</summary>
internal sealed class CountedContent : HttpContent
{
    private readonly HttpContent _inner;
    private readonly Action<long, long> _sent;

    public CountedContent(HttpContent inner, Action<long, long> sent)
    {
        (_inner, _sent) = (inner, sent);
        foreach (var (name, values) in inner.Headers)
        {
            Headers.TryAddWithoutValidation(name, values);
        }
    }

    protected override bool TryComputeLength(out long length)
    {
        length = _inner.Headers.ContentLength ?? 0;
        return _inner.Headers.ContentLength is not null;
    }

    protected override Task SerializeToStreamAsync(Stream stream, TransportContext? context) => SerializeToStreamAsync(stream, context, CancellationToken.None);

    protected override async Task SerializeToStreamAsync(Stream stream, TransportContext? context, CancellationToken cancellationToken)
    {
        await using var source = await _inner.ReadAsStreamAsync(cancellationToken).ConfigureAwait(false);
        var total = source.Length;
        var buffer = new byte[1 << 14];
        long done = 0;
        while (await source.ReadAsync(buffer, cancellationToken).ConfigureAwait(false) is > 0 and var n)
        {
            await stream.WriteAsync(buffer.AsMemory(0, n), cancellationToken).ConfigureAwait(false);
            done += n;
            _sent(done, total);
        }
    }

    protected override void Dispose(bool disposing)
    {
        if (disposing)
        {
            _inner.Dispose();
        }

        base.Dispose(disposing);
    }
}
