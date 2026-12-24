using System.Globalization;
using System.Net.Http.Headers;
using System.Security.Authentication;
using System.Text;
using System.Text.Encodings.Web;
using System.Text.Json;
using System.Text.Json.Serialization;
using Andruna.Manager.Core.Reports;

namespace Andruna.Manager.Core.Diagnostics;

/// <summary>Where "Send report" sends to: the report worker's address and its shared key.</summary>
public sealed record ReportEndpointConfig(Uri BaseUri, string Key);

/// <summary>
/// The report worker (services/report-worker, ADR 0161). Set at build time
/// by the maintainer once the worker is deployed; while <see cref="Url"/> is
/// empty, the Send report buttons are hidden and the manager makes no
/// connection at all.
/// </summary>
public static class ReportEndpoint
{
    /// <summary>The worker's address, for example <c>https://andruna-report.example.workers.dev</c>.</summary>
    public const string Url = "https://andruna-report.8140hp.workers.dev";

    /// <summary>
    /// The value sent in <c>X-Report-Key</c>. It ships in the app, so it is
    /// readable by anyone and is no authentication: it keeps casual
    /// scanners away from the worker, nothing more.
    /// </summary>
    public const string Key = "f2d5cc022df55d0d2db8725359321373a00d755df82575a5d5da94d681e138b4";

    /// <summary>Environment variables that override the two values (Debug builds and tests).</summary>
    public const string UrlVariable = "ANDRUNA_REPORT_ENDPOINT";
    public const string KeyVariable = "ANDRUNA_REPORT_KEY";

    /// <summary>The built-in endpoint, or null when none is set.</summary>
    public static ReportEndpointConfig? BuiltIn => Resolve(null);

    /// <summary>
    /// The endpoint: <paramref name="environment"/>'s values when it has an
    /// address, else the built-in ones; null when neither has an https
    /// address (an http address is taken only for localhost, for tests).
    /// </summary>
    public static ReportEndpointConfig? Resolve(Func<string, string?>? environment, string url = Url, string key = Key)
    {
        if (environment?.Invoke(UrlVariable) is { Length: > 0 } overridden)
        {
            url = overridden;
            key = environment(KeyVariable) ?? string.Empty;
        }

        if (string.IsNullOrWhiteSpace(url) || !Uri.TryCreate(url.Trim(), UriKind.Absolute, out var uri))
        {
            return null;
        }

        var allowed = uri.Scheme == Uri.UriSchemeHttps || (uri.Scheme == Uri.UriSchemeHttp && uri.IsLoopback);
        return allowed ? new ReportEndpointConfig(uri, key) : null;
    }
}

/// <summary>What a sent report is: a crash, a problem or a suggestion.</summary>
public enum SendKind
{
    Crash,
    Problem,
    Suggestion,
}

/// <summary>How what is sent is written.</summary>
internal static class WireJson
{
    /// <summary>
    /// Letters as they are: written as <c>\uXXXX</c> a Hebrew log is three
    /// times as long and past the service's limit. The result is only ever
    /// the body of a request, never part of an HTML page.
    /// </summary>
    public static readonly JsonSerializerOptions Options = new() { Encoder = JavaScriptEncoder.UnsafeRelaxedJsonEscaping };
}

/// <summary>
/// Exactly what is sent, field by field (the JSON the worker takes). Every
/// text in it is already redacted.
/// </summary>
public sealed record ReportPayload(
    [property: JsonPropertyName("kind")] string Kind,
    [property: JsonPropertyName("reason")] string Reason,
    [property: JsonPropertyName("package")] string Package,
    [property: JsonPropertyName("andruna_version")] string AndrunaVersion,
    [property: JsonPropertyName("windows_version")] string WindowsVersion,
    [property: JsonPropertyName("architecture")] string Architecture,
    [property: JsonPropertyName("language")] string Language,
    [property: JsonPropertyName("description")] string Description,
    [property: JsonPropertyName("crash")] string Crash,
    [property: JsonPropertyName("log")] string Log)
{
    /// <summary>How many pictures follow the report (ADR 0261); left out when none, as before there were any.</summary>
    [JsonPropertyName("pictures")]
    [JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingDefault)]
    public int Pictures { get; init; }

    /// <summary>The installation files that follow (ADR 0266); left out when the user did not ask for them.</summary>
    [JsonPropertyName("installation_files")]
    [JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingNull)]
    public IReadOnlyList<AnnouncedFile>? InstallationFiles { get; init; }

    /// <summary>The hash of a random value kept on this PC, by which a reply proves that the report is the user's (<see cref="ReplySecret"/>).</summary>
    [JsonPropertyName("reporter")]
    [JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingNull)]
    public string? Reporter { get; init; }

    /// <summary>The same for each try of one report (<see cref="ReplySecret.RequestId"/>), so that the service files it once.</summary>
    [JsonPropertyName("request_id")]
    [JsonIgnore(Condition = JsonIgnoreCondition.WhenWritingNull)]
    public string? RequestId { get; init; }

    /// <summary>The worker's path for this report.</summary>
    [JsonIgnore]
    public string Path => Kind == "suggestion" ? "feedback" : "report";

    public string ToJson() => JsonSerializer.Serialize(this, WireJson.Options);

    /// <summary>
    /// The text the review screen shows: every field that is sent, with its
    /// value, in the order the issue shows them. Field names stay English,
    /// as in the public issue.
    /// </summary>
    public string Preview()
    {
        var b = new StringBuilder();
        b.AppendLine(CultureInfo.InvariantCulture, $"Kind: {Kind} ({Reason})");
        b.AppendLine(CultureInfo.InvariantCulture, $"Andruna: {AndrunaVersion}");
        b.AppendLine(CultureInfo.InvariantCulture, $"Windows: {WindowsVersion}");
        b.AppendLine(CultureInfo.InvariantCulture, $"Processor: {Architecture}");
        b.AppendLine(CultureInfo.InvariantCulture, $"App language: {Language}");
        if (Package.Length > 0)
        {
            b.AppendLine(CultureInfo.InvariantCulture, $"App: {Package}");
        }

        if (Pictures > 0)
        {
            b.AppendLine(CultureInfo.InvariantCulture, $"Pictures: {Pictures}");
        }

        if (Reporter is not null)
        {
            b.AppendLine(CultureInfo.InvariantCulture, $"Hash of a random number, for replies as the reporter: {Reporter}");
        }

        if (RequestId is not null)
        {
            b.AppendLine(CultureInfo.InvariantCulture, $"Random number of this report, so that it is filed once (not public): {RequestId}");
        }

        if (InstallationFiles is { Count: > 0 } files)
        {
            b.AppendLine().AppendLine("Installation files (only names, sizes and SHA-256 are public):");
            foreach (var f in files)
            {
                b.AppendLine(CultureInfo.InvariantCulture, $"{f.Name} ({f.Size:N0} bytes)");
            }
        }

        b.AppendLine().AppendLine("Description:").AppendLine(Description.Length > 0 ? Description : "(none)");
        if (Crash.Length > 0)
        {
            b.AppendLine().AppendLine("Crash:").AppendLine(Crash);
        }

        if (Log.Length > 0)
        {
            b.AppendLine().AppendLine("Log:").AppendLine(Log);
        }

        return b.ToString().TrimEnd();
    }
}

/// <summary>Builds the payload of a sent report, with personal data removed.</summary>
public static class ReportPayloadBuilder
{
    public const int MinDescription = 10;
    public const int MaxDescription = 2000;

    /// <summary>The longest log sent: the worker keeps the same, newest end first.</summary>
    public const int MaxLog = 50_000;

    /// <summary>The longest crash text sent: the worker keeps the same, its beginning.</summary>
    public const int MaxCrash = 4_000;

    /// <summary>
    /// The most of <see cref="MaxLog"/> the crash details take: they come
    /// ahead of the log lines, which must not push them out, and leave room
    /// for what led to the crash.
    /// </summary>
    public const int MaxDetails = 24_000;

    private const string LogHeading = "\n\n--- Log ---\n";

    /// <summary>Whether <paramref name="description"/> is enough: optional for a crash, else at least <see cref="MinDescription"/> characters.</summary>
    public static bool DescriptionOk(SendKind kind, string? description)
    {
        var length = (description ?? string.Empty).Trim().Length;
        return length <= MaxDescription && (kind == SendKind.Crash || length >= MinDescription);
    }

    /// <summary>A crash in plain English for the public issue: the exit code and what the runtime said.</summary>
    public static string CrashText(uint exitCode, string reason)
    {
        var what = exitCode switch
        {
            0xC0000005 => " (access violation)",
            0xC00000FD => " (stack overflow)",
            0xC0000409 => " (fast fail)",
            0xC0000374 => " (heap corruption)",
            0xC0000017 or 0xC000012D => " (out of memory)",
            _ => string.Empty,
        };
        var text = $"Exit code: 0x{exitCode:X8}{what}";
        return string.IsNullOrWhiteSpace(reason) ? text : text + "\n" + reason.Trim();
    }

    /// <summary>
    /// The worker's reason for a crash: a native fault (an NTSTATUS error, or
    /// a signal with the "core" action as andruna-lx writes it into the exit
    /// code), a Java exception, or a plain exit code (an app that ended
    /// itself, <paramref name="closed"/>, too).
    /// </summary>
    public static string CrashReason(uint exitCode, string reason, bool closed = false)
    {
        const uint signalBase = 0xE0A00000, core = 0x80;
        var signal = (exitCode & 0xFFFFFF00) == signalBase;
        if (closed)
        {
            return "exit_code";
        }

        return signal ? (exitCode & core) != 0 ? "native_crash" : "exception"
            : exitCode >= 0xC0000000 ? "native_crash"
            : !string.IsNullOrWhiteSpace(reason) ? "exception" : "exit_code";
    }

    /// <summary>
    /// The payload: <paramref name="description"/>, <paramref name="crash"/>
    /// and <paramref name="logs"/> redacted; the logs (null or empty: none;
    /// never for a suggestion) are cut to their newest characters after
    /// redaction, each to its share (<see cref="ReportLogs.Compose"/>). <paramref name="details"/> (the
    /// whole exception, the native stack, the app's version) are redacted
    /// too and stand ahead of the log; without the log, as much of them as
    /// fits follows the crash.
    /// </summary>
    public static ReportPayload Build(
        SendKind kind,
        string? package,
        string andrunaVersion,
        string windowsVersion,
        string architecture,
        string language,
        string description,
        string? crash,
        uint crashExitCode,
        string? crashReason,
        IReadOnlyList<LogPart>? logs,
        RedactionContext redaction,
        bool closed = false,
        string? details = null)
    {
        var reason = kind switch
        {
            SendKind.Crash => CrashReason(crashExitCode, crashReason ?? string.Empty, closed),
            _ => string.IsNullOrEmpty(package) ? "andruna" : "app",
        };
        var sentDetails = kind == SendKind.Crash ? Redactor.Redact(details ?? string.Empty, redaction).Trim() : string.Empty;
        var sentCrash = kind == SendKind.Suggestion ? string.Empty : KeepStart(Redactor.Redact(crash ?? string.Empty, redaction).Trim(), MaxCrash);
        var sentLog = string.Empty;
        if (logs is { Count: > 0 } && kind != SendKind.Suggestion)
        {
            var head = sentDetails.Length > 0 ? KeepStart(sentDetails, MaxDetails) + LogHeading : string.Empty;
            // Far more than fits is not redacted for nothing.
            sentLog = head + ReportLogs.Compose(
                logs.Select(p => p with { Text = Redactor.Redact(KeepNewest(p.Text, 4 * MaxLog), redaction).TrimEnd() }).ToList(),
                MaxLog - head.Length);
        }
        else if (sentDetails.Length > 0)
        {
            sentCrash = KeepStart(sentCrash + "\n\n" + sentDetails, MaxCrash);
        }

        var text = description.Trim();
        return new ReportPayload(
            kind.ToString().ToLowerInvariant(),
            reason,
            package ?? string.Empty,
            andrunaVersion,
            windowsVersion,
            architecture,
            language.StartsWith("he", StringComparison.OrdinalIgnoreCase) ? "he" : "en",
            Redactor.Redact(text.Length > MaxDescription ? text[..MaxDescription] : text, redaction),
            sentCrash,
            sentLog);
    }

    /// <summary>The first <paramref name="max"/> characters of <paramref name="text"/>, up to a line end, with a note when there was more.</summary>
    public static string KeepStart(string text, int max)
    {
        const string more = "\n... cut";
        if (text.Length <= max)
        {
            return text;
        }

        var cut = text[..(max - more.Length)];
        var nl = cut.LastIndexOf('\n');
        return (nl > cut.Length - 1000 && nl > 0 ? cut[..nl] : cut) + more;
    }

    /// <summary>The last <paramref name="max"/> characters of <paramref name="text"/>, from a line start.</summary>
    public static string KeepNewest(string text, int max)
    {
        if (text.Length <= max)
        {
            return text;
        }

        var cut = text[^max..];
        var nl = cut.IndexOf('\n', StringComparison.Ordinal);
        return nl >= 0 && nl < 1000 ? cut[(nl + 1)..] : cut;
    }
}

/// <summary>Why a send did not work.</summary>
public enum SendFailure
{
    None,

    /// <summary>No connection (no network, the name not found, refused).</summary>
    Network,

    /// <summary>No answer in time.</summary>
    Timeout,

    /// <summary>An answer that is not the worker's JSON (a filter's block page) or a secure connection a filter broke.</summary>
    Blocked,

    /// <summary>The worker's rate limit (429).</summary>
    TooMany,

    /// <summary>The worker refused the key (401, 403).</summary>
    Refused,

    /// <summary>The worker refused the report as malformed (4xx).</summary>
    Invalid,

    /// <summary>The worker or GitHub failed (5xx).</summary>
    Server,
}

/// <summary>What became of a report's pictures (ADR 0261). The report itself was filed.</summary>
public enum PicturesResult
{
    /// <summary>The report had none.</summary>
    None,

    /// <summary>They are in the issue.</summary>
    Sent,

    /// <summary>The report service does not take pictures: an older one, or one without a place for them.</summary>
    NotSupported,

    /// <summary>They did not get through, or were refused.</summary>
    Failed,
}

/// <summary>The result of a send: the issue on success, else why not.</summary>
public sealed record SendResult(SendFailure Failure, int? Issue = null, Uri? IssueUrl = null, bool Duplicate = false, string? Error = null, int? Status = null)
{
    public bool Ok => Failure == SendFailure.None;

    public PicturesResult Pictures { get; init; }

    /// <summary>What the worker gave to upload the announced pictures with, or null.</summary>
    internal string? Ticket { get; init; }

    /// <summary>What the worker gave to upload the announced installation files with, or null.</summary>
    internal string? FilesTicket { get; init; }

    /// <summary>Why there is no <see cref="FilesTicket"/>; null also when an older worker said nothing.</summary>
    internal string? FilesError { get; init; }

    /// <summary>The comment this report became, when the crash was already reported.</summary>
    public long? CommentId { get; init; }

    /// <summary>How many comments the issue has with this report; null when the worker did not say.</summary>
    public int? Comments { get; init; }
}

/// <summary>
/// Sends a report to the worker: one HTTPS POST when the user chooses Send,
/// and a second one with its pictures when there are any (ADR 0261).
/// The one automatic report is the installer report of ADR 0174
/// (<see cref="InstallerReportQueue"/>); nothing else is sent (no
/// telemetry, no other background traffic).
/// </summary>
public sealed class ReportClient(HttpClient http, ReportEndpointConfig endpoint, TimeSpan? timeout = null)
{
    public static readonly TimeSpan DefaultTimeout = TimeSpan.FromSeconds(30);

    /// <summary>For up to 4 MB of pictures over a slow connection.</summary>
    public static readonly TimeSpan PicturesTimeout = TimeSpan.FromMinutes(3);

    private readonly TimeSpan _timeout = timeout ?? DefaultTimeout;

    /// <summary>A client for the manager: no proxy settings of its own (Windows' are used), no cookies.</summary>
    public static HttpClient NewHttpClient() => new(new SocketsHttpHandler { UseCookies = false, AllowAutoRedirect = false })
    {
        Timeout = Timeout.InfiniteTimeSpan,
    };

    public Task<SendResult> SendAsync(ReportPayload payload, CancellationToken cancel = default) =>
        PostAsync(payload.Path, Json(payload.ToJson()), _timeout, cancel);

    /// <summary>
    /// Sends the report, then its pictures. The report comes first and alone,
    /// so whatever happens to the pictures (an older worker does not know
    /// them) it is filed; <see cref="SendResult.Pictures"/> says what became
    /// of them.
    /// </summary>
    /// <param name="filedAs">Hears of the filed report before its pictures go.</param>
    /// <param name="progress">The bytes of the pictures sent, and all of them.</param>
    public async Task<SendResult> SendAsync(ReportPayload payload, IReadOnlyList<ReportPicture> pictures, CancellationToken cancel = default, Action<SendResult>? filedAs = null, Action<long, long>? progress = null)
    {
        var filed = await SendAsync(payload with { Pictures = pictures.Count }, cancel).ConfigureAwait(false);
        if (filed.Ok)
        {
            filedAs?.Invoke(filed);
        }

        if (!filed.Ok || pictures.Count == 0)
        {
            return filed;
        }

        if (filed.Ticket is not { } ticket)
        {
            return filed with { Pictures = PicturesResult.NotSupported };
        }

        // Quoted names and an unquoted boundary: the form every parser reads.
        var boundary = "andruna-" + Guid.NewGuid().ToString("N");
        var form = new MultipartFormDataContent(boundary);
        form.Headers.ContentType = MediaTypeHeaderValue.Parse("multipart/form-data; boundary=" + boundary);
        for (var i = 0; i < pictures.Count; i++)
        {
            var part = new ByteArrayContent(pictures[i].Bytes);
            part.Headers.ContentType = new MediaTypeHeaderValue(pictures[i].MediaType);
            part.Headers.ContentDisposition = new ContentDispositionHeaderValue("form-data") { Name = "\"picture\"", FileName = $"\"{i + 1}\"" };
            form.Add(part);
        }

        // Read once into memory, so that its length is known.
        await form.LoadIntoBufferAsync(cancel).ConfigureAwait(false);
        using var counted = new CountedContent(form, progress ?? ((_, _) => { }));
        try
        {
            var sent = await PostAsync("pictures?ticket=" + Uri.EscapeDataString(ticket), counted, PicturesTimeout, cancel).ConfigureAwait(false);
            return filed with { Pictures = sent.Ok ? PicturesResult.Sent : PicturesResult.Failed, Error = sent.Error };
        }
        catch (OperationCanceledException)
        {
            // The report is filed all the same, and the user must hear it.
            return filed with { Pictures = PicturesResult.Failed };
        }
    }

    private static StringContent Json(string json) => new(json, Encoding.UTF8, "application/json");

    /// <summary>Sends an installer report (ADR 0174) to the worker's <c>/installer</c>.</summary>
    public Task<SendResult> SendAsync(InstallerReportPayload payload, CancellationToken cancel = default) =>
        PostAsync(InstallerReportPayload.Path, Json(payload.ToJson()), _timeout, cancel);

    private async Task<SendResult> PostAsync(string path, HttpContent content, TimeSpan timeout, CancellationToken cancel)
    {
        using var timer = CancellationTokenSource.CreateLinkedTokenSource(cancel);
        timer.CancelAfter(timeout);
        var uri = new Uri(endpoint.BaseUri, path);
        using var request = new HttpRequestMessage(HttpMethod.Post, uri)
        {
            Content = content,
        };
        request.Headers.Add("X-Report-Key", endpoint.Key);
        request.Headers.Accept.Add(new MediaTypeWithQualityHeaderValue("application/json"));

        try
        {
            using var response = await http.SendAsync(request, HttpCompletionOption.ResponseContentRead, timer.Token).ConfigureAwait(false);
            var text = await response.Content.ReadAsStringAsync(timer.Token).ConfigureAwait(false);
            return Interpret((int)response.StatusCode, response.Content.Headers.ContentType?.MediaType, text);
        }
        catch (OperationCanceledException) when (!cancel.IsCancellationRequested)
        {
            return new SendResult(SendFailure.Timeout);
        }
        catch (HttpRequestException e) when (e.InnerException is AuthenticationException || e.HttpRequestError == HttpRequestError.SecureConnectionError)
        {
            // A filtering proxy whose certificate Windows does not trust, or one that cuts the TLS handshake.
            return new SendResult(SendFailure.Blocked, Error: e.Message);
        }
        catch (HttpRequestException e)
        {
            return new SendResult(SendFailure.Network, Error: e.Message);
        }
    }

    /// <summary>
    /// Reads the worker's answer. Anything that is not its JSON (an HTML page,
    /// plain text, another JSON) is a filter or proxy answering in its place.
    /// </summary>
    public static SendResult Interpret(int status, string? mediaType, string text)
    {
        if (!TryReadAnswer(text, out var answer))
        {
            return new SendResult(SendFailure.Blocked, Error: LooksLikeHtml(mediaType, text) ? "html" : "not_json", Status: status);
        }

        if (status is >= 200 and < 300 && answer.Ok && answer.Issue is > 0 && Uri.TryCreate(answer.Url, UriKind.Absolute, out var url)
            && url.Scheme == Uri.UriSchemeHttps)
        {
            return new SendResult(SendFailure.None, answer.Issue, url, answer.Duplicate, Status: status) 
            {
                Ticket = answer.Ticket,
                FilesTicket = answer.FilesTicket,
                FilesError = answer.FilesError,
                CommentId = answer.Comment,
                Comments = answer.Comments,
            };
        }

        // An earlier try of the same report is still on its way there: as unknown as one that got no answer.
        var failure = answer.Error == "in_progress" ? SendFailure.Timeout : FailureOf(status);
        return new SendResult(failure, Error: answer.Error, Status: status);
    }

    /// <summary>What an answer of the worker that is no success means.</summary>
    internal static SendFailure FailureOf(int status) => status switch
    {
        429 => SendFailure.TooMany,
        401 or 403 => SendFailure.Refused,
        >= 500 => SendFailure.Server,
        >= 400 => SendFailure.Invalid,
        _ => SendFailure.Server,
    };

    private static bool LooksLikeHtml(string? mediaType, string text) =>
        mediaType is "text/html" or "application/xhtml+xml"
        || text.TrimStart().StartsWith('<');

    private sealed record Answer(bool Ok, int? Issue, string? Url, bool Duplicate, string? Error)
    {
        public string? Ticket { get; init; }

        public string? FilesTicket { get; init; }

        public string? FilesError { get; init; }

        public long? Comment { get; init; }

        public int? Comments { get; init; }
    }

    private static string? Text(JsonElement parent, string name, string field) =>
        parent.TryGetProperty(name, out var p) && p.ValueKind == JsonValueKind.Object
        && p.TryGetProperty(field, out var t) && t.ValueKind == JsonValueKind.String ? t.GetString() : null;

    private static long? Number(JsonElement parent, string name, string field) =>
        parent.TryGetProperty(name, out var p) && p.ValueKind == JsonValueKind.Object
        && p.TryGetProperty(field, out var t) && t.ValueKind == JsonValueKind.Number && t.TryGetInt64(out var n) ? n : null;

    private static bool TryReadAnswer(string text, out Answer answer)
    {
        answer = new Answer(false, null, null, false, null);
        try
        {
            using var doc = JsonDocument.Parse(text);
            var root = doc.RootElement;
            if (root.ValueKind != JsonValueKind.Object || !root.TryGetProperty("ok", out var ok) || ok.ValueKind is not (JsonValueKind.True or JsonValueKind.False))
            {
                return false;
            }

            int? issue = root.TryGetProperty("issue", out var i) && i.ValueKind == JsonValueKind.Number && i.TryGetInt32(out var n) ? n : null;
            var url = root.TryGetProperty("url", out var u) && u.ValueKind == JsonValueKind.String ? u.GetString() : null;
            var duplicate = root.TryGetProperty("duplicate", out var d) && d.ValueKind == JsonValueKind.True;
            var error = root.TryGetProperty("error", out var e) && e.ValueKind == JsonValueKind.String ? e.GetString() : null;
            answer = new Answer(ok.ValueKind == JsonValueKind.True, issue, url, duplicate, error)
            {
                Ticket = Text(root, "pictures", "upload"),
                FilesTicket = Text(root, "files", "upload"),
                FilesError = Text(root, "files", "error"),
                Comment = Number(root, "follow", "comment"),
                Comments = (int?)Math.Clamp(Number(root, "follow", "comments") ?? -1, -1, int.MaxValue) is >= 0 and var c ? c : null,
            };
            return true;
        }
        catch (JsonException)
        {
            return false;
        }
    }
}
