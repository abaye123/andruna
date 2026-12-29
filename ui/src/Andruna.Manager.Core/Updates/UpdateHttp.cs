using System.Net;
using System.Net.Http.Headers;
using System.Security.Authentication;
using System.Text;

namespace Andruna.Manager.Core.Updates;

/// <summary>Why an update step did not work.</summary>
public enum UpdateFailure
{
    None,

    /// <summary>No connection, or it broke.</summary>
    Network,

    /// <summary>An answer that is not GitHub's (a filter's page), or a secure connection a filter broke.</summary>
    Blocked,

    /// <summary>GitHub's limit for this network's address.</summary>
    RateLimited,

    /// <summary>GitHub answered with an error.</summary>
    Server,

    /// <summary>The file on the server is not the one that was agreed to.</summary>
    AssetChanged,

    /// <summary>Not enough free disk space.</summary>
    NoSpace,

    /// <summary>A file could not be written or read.</summary>
    Disk,

    /// <summary>The downloaded file is not the published one (size or SHA-256).</summary>
    Corrupt,

    /// <summary>The installer is not signed by Andruna's certificate, or not the version it claims to be.</summary>
    Untrusted,

    /// <summary>The installer did not start.</summary>
    InstallerStart,

    /// <summary>The installer could not replace files in use; the old version is unchanged.</summary>
    FilesInUse,

    /// <summary>The installer ended without finishing.</summary>
    InstallerFailed,
}

/// <summary>The answer to a request for the release list.</summary>
public sealed record FeedResult(
    UpdateFailure Failure,
    IReadOnlyList<UpdateRelease>? Releases = null,
    string? ETag = null,
    bool NotModified = false,
    TimeSpan? RetryAfter = null,
    string? Detail = null);

/// <summary>The answer to a request for a small file.</summary>
public sealed record BytesResult(UpdateFailure Failure, byte[]? Bytes = null, string? Detail = null);

/// <summary>How a download attempt ended.</summary>
public sealed record DownloadResult(UpdateFailure Failure, bool Resumed = false, TimeSpan? RetryAfter = null, string? Detail = null);

/// <summary>
/// The two requests of the updater (ADR 0193): the release list, and the
/// installer once the user agreed. They carry nothing about the user or the
/// PC: a fixed user agent, and the ETag GitHub gave for its own answer.
/// </summary>
public sealed class UpdateHttp(HttpClient http, TimeSpan? timeout = null)
{
    public const string UserAgent = "Andruna-Updater";

    /// <summary>The longest wait for an answer, and for the next bytes of a download.</summary>
    public static readonly TimeSpan DefaultTimeout = TimeSpan.FromSeconds(60);

    private const int MaxList = 8 * 1024 * 1024;

    /// <summary>How often a download's bytes are forced to the disk.</summary>
    private const long FlushEvery = 16 * 1024 * 1024;

    private readonly TimeSpan _timeout = timeout ?? DefaultTimeout;

    /// <summary>
    /// The product's client: certificates are checked against Windows' store
    /// and requests follow Windows' proxy settings (.NET's defaults), so a
    /// filtering provider's root certificate works; no cookies. Redirects
    /// are followed, never from https to http.
    /// </summary>
    public static HttpClient NewHttpClient() => new(new SocketsHttpHandler
    {
        UseCookies = false,
        AllowAutoRedirect = true,
        MaxAutomaticRedirections = 5,
        ConnectTimeout = TimeSpan.FromSeconds(30),
    })
    {
        Timeout = Timeout.InfiniteTimeSpan,
    };

    /// <summary>Asks for the release list, only if it changed since <paramref name="etag"/>.</summary>
    public async Task<FeedResult> FetchAsync(UpdateSource source, string architecture, string? etag, CancellationToken cancel)
    {
        using var timer = CancellationTokenSource.CreateLinkedTokenSource(cancel);
        timer.CancelAfter(_timeout);
        using var request = NewRequest(source.Releases, "application/vnd.github+json");
        request.Headers.Add("X-GitHub-Api-Version", "2022-11-28");
        if (etag is not null)
        {
            request.Headers.TryAddWithoutValidation("If-None-Match", etag);
        }

        try
        {
            using var response = await http.SendAsync(request, HttpCompletionOption.ResponseHeadersRead, timer.Token).ConfigureAwait(false);
            if (response.StatusCode == HttpStatusCode.NotModified && etag is not null)
            {
                return new FeedResult(UpdateFailure.None, ETag: etag, NotModified: true);
            }

            if (!response.IsSuccessStatusCode)
            {
                var (failure, after) = Refusal(response);
                return new FeedResult(failure, RetryAfter: after, Detail: $"HTTP {(int)response.StatusCode}");
            }

            var bytes = await ReadLimitedAsync(response.Content, MaxList, timer.Token).ConfigureAwait(false);
            return bytes is not null && ReleaseList.Parse(Encoding.UTF8.GetString(bytes), architecture, source.Downloads) is { } list
                ? new FeedResult(UpdateFailure.None, list, response.Headers.ETag?.ToString())
                : new FeedResult(UpdateFailure.Blocked, Detail: "the answer is not a release list");
        }
        catch (Exception e) when (Failure(e, cancel) is { } f)
        {
            return new FeedResult(f, Detail: e.Message);
        }
    }

    /// <summary>Gets a file of at most <paramref name="max"/> bytes into memory (the list of extra components, ADR 0286). What it is, the caller checks.</summary>
    public async Task<BytesResult> FetchBytesAsync(Uri address, int max, CancellationToken cancel)
    {
        using var timer = CancellationTokenSource.CreateLinkedTokenSource(cancel);
        timer.CancelAfter(_timeout);
        using var request = NewRequest(address, "*/*");
        try
        {
            using var response = await http.SendAsync(request, HttpCompletionOption.ResponseHeadersRead, timer.Token).ConfigureAwait(false);
            if (response.StatusCode is HttpStatusCode.NotFound or HttpStatusCode.Gone)
            {
                return new BytesResult(UpdateFailure.Server, Detail: $"HTTP {(int)response.StatusCode}");
            }

            if (!response.IsSuccessStatusCode)
            {
                return new BytesResult(Refusal(response).Failure, Detail: $"HTTP {(int)response.StatusCode}");
            }

            if (response.Content.Headers.ContentType?.MediaType is "text/html" or "application/xhtml+xml")
            {
                return new BytesResult(UpdateFailure.Blocked, Detail: "a page came in place of the file");
            }

            return await ReadLimitedAsync(response.Content, max, timer.Token).ConfigureAwait(false) is { } bytes
                ? new BytesResult(UpdateFailure.None, bytes)
                : new BytesResult(UpdateFailure.Blocked, Detail: "the file is too long");
        }
        catch (Exception e) when (Failure(e, cancel) is { } f)
        {
            return new BytesResult(f, Detail: e.Message);
        }
        catch (IOException e)
        {
            // The connection broke while the body came: nothing here touches the disk.
            return new BytesResult(UpdateFailure.Network, Detail: e.Message);
        }
    }

    /// <summary>
    /// Downloads <paramref name="asset"/> into <paramref name="partial"/>,
    /// continuing what is there when the server confirms it is the same file
    /// (a Range request with If-Range and <paramref name="etag"/>); else the
    /// file starts over, so bytes of two files never meet. Stopping at any
    /// point keeps what arrived. The content is not verified here.
    /// </summary>
    /// <param name="asset">The installer agreed to.</param>
    /// <param name="partial">The partial file, created when missing.</param>
    /// <param name="etag">The ETag the bytes in the partial file came with.</param>
    /// <param name="saveETag">Keeps the file's ETag for the next attempt; called before its first byte is written.</param>
    /// <param name="progress">Told the bytes there are.</param>
    /// <param name="cancel">Stops the download; what arrived stays.</param>
    public async Task<DownloadResult> DownloadAsync(UpdateAsset asset, string partial, string? etag, Action<string?> saveETag, Action<long> progress, CancellationToken cancel)
    {
        try
        {
            var file = new FileStream(partial, FileMode.OpenOrCreate, FileAccess.Write, FileShare.Read, 1 << 16, useAsync: true);
            await using (file.ConfigureAwait(false))
            {
                return await DownloadAsync(asset, file, etag, saveETag, progress, cancel).ConfigureAwait(false);
            }
        }
        catch (Exception e) when (Failure(e, cancel) is { } f)
        {
            return new DownloadResult(f, Detail: e.Message);
        }
        catch (IOException e)
        {
            var full = (e.HResult & 0xFFFF) is 0x70 or 0x27; // ERROR_DISK_FULL, ERROR_HANDLE_DISK_FULL
            return new DownloadResult(full ? UpdateFailure.NoSpace : UpdateFailure.Disk, Detail: e.Message);
        }
        catch (UnauthorizedAccessException e)
        {
            return new DownloadResult(UpdateFailure.Disk, Detail: e.Message);
        }
    }

    private async Task<DownloadResult> DownloadAsync(UpdateAsset asset, FileStream file, string? etag, Action<string?> saveETag, Action<long> progress, CancellationToken cancel)
    {
        if (file.Length == asset.Size)
        {
            progress(file.Length);
            return new DownloadResult(UpdateFailure.None, Resumed: true);
        }

        // Only a strong ETag can tie a range to the same file.
        var tag = EntityTagHeaderValue.TryParse(etag, out var t) && !t.IsWeak ? t : null;
        if (tag is null || file.Length > asset.Size)
        {
            file.SetLength(0);
        }

        using var response = await GetAsync(asset, file.Length, tag, cancel).ConfigureAwait(false);
        var partial = response.StatusCode == HttpStatusCode.PartialContent;
        if (response.StatusCode is HttpStatusCode.RequestedRangeNotSatisfiable or HttpStatusCode.PreconditionFailed
            || (partial && !Continues(response, file.Length, asset.Size, tag)))
        {
            // Not the rest of this file: nothing of it is used, and the next attempt starts over.
            file.SetLength(0);
            saveETag(null);
            return new DownloadResult(UpdateFailure.AssetChanged, Detail: "the server did not continue the same file");
        }

        if (response.StatusCode is HttpStatusCode.NotFound or HttpStatusCode.Gone)
        {
            return new DownloadResult(UpdateFailure.AssetChanged, Detail: $"HTTP {(int)response.StatusCode}");
        }

        if (!response.IsSuccessStatusCode)
        {
            var (failure, after) = Refusal(response);
            return new DownloadResult(failure, RetryAfter: after, Detail: $"HTTP {(int)response.StatusCode}");
        }

        if (!partial)
        {
            if (response.Content.Headers.ContentType?.MediaType is "text/html" or "application/xhtml+xml")
            {
                return new DownloadResult(UpdateFailure.Blocked, Detail: "a page came in place of the file");
            }

            if (file.Length > 0 && response.Headers.ETag is { } now && !now.Equals(tag))
            {
                // Another file than the one this partial file is of. Before
                // all of it comes, the list says which file it should be.
                file.SetLength(0);
                saveETag(null);
                return new DownloadResult(UpdateFailure.AssetChanged, Detail: "the file was replaced");
            }

            // The whole file; a server without ranges sends it again.
            file.SetLength(0);
            saveETag(response.Headers.ETag?.ToString());
            if (response.Content.Headers.ContentLength is { } length && length != asset.Size)
            {
                return new DownloadResult(UpdateFailure.AssetChanged, Detail: $"the file has {length} bytes, not {asset.Size}");
            }
        }

        file.Seek(0, SeekOrigin.End);
        progress(file.Position);
        return await CopyAsync(response, file, asset.Size, partial, progress, cancel).ConfigureAwait(false);
    }

    private async Task<HttpResponseMessage> GetAsync(UpdateAsset asset, long offset, EntityTagHeaderValue? tag, CancellationToken cancel)
    {
        using var timer = CancellationTokenSource.CreateLinkedTokenSource(cancel);
        timer.CancelAfter(_timeout);
        using var request = NewRequest(new Uri(asset.Url), "application/octet-stream");
        if (offset > 0)
        {
            request.Headers.Range = new RangeHeaderValue(offset, null);
            request.Headers.IfRange = new RangeConditionHeaderValue(tag!);
        }

        return await http.SendAsync(request, HttpCompletionOption.ResponseHeadersRead, timer.Token).ConfigureAwait(false);
    }

    private static bool Continues(HttpResponseMessage response, long offset, long size, EntityTagHeaderValue? tag) =>
        offset > 0
        && response.Content.Headers.ContentRange is { Unit: "bytes" } range
        && range.From == offset
        && range.Length == size
        && (response.Headers.ETag is null || response.Headers.ETag.Equals(tag));

    private async Task<DownloadResult> CopyAsync(HttpResponseMessage response, FileStream file, long size, bool resumed, Action<long> progress, CancellationToken cancel)
    {
        var body = await response.Content.ReadAsStreamAsync(cancel).ConfigureAwait(false);
        var buffer = new byte[1 << 16];
        var flushed = file.Position;
        using var stall = CancellationTokenSource.CreateLinkedTokenSource(cancel);
        while (true)
        {
            int n;
            try
            {
                stall.CancelAfter(_timeout);
                n = await body.ReadAsync(buffer, stall.Token).ConfigureAwait(false);
            }
            catch (IOException e)
            {
                // The connection broke: what arrived stays. (A disk error comes from the write below.)
                return new DownloadResult(UpdateFailure.Network, resumed, Detail: e.Message);
            }

            if (n == 0)
            {
                await file.FlushAsync(CancellationToken.None).ConfigureAwait(false);
                return file.Position == size
                    ? new DownloadResult(UpdateFailure.None, resumed)
                    : new DownloadResult(UpdateFailure.Network, resumed, Detail: "the connection ended early");
            }

            if (file.Position + n > size)
            {
                file.SetLength(0);
                return new DownloadResult(UpdateFailure.AssetChanged, resumed, Detail: "the file is longer than stated");
            }

            await file.WriteAsync(buffer.AsMemory(0, n), CancellationToken.None).ConfigureAwait(false);
            if (file.Position - flushed >= FlushEvery)
            {
                file.Flush(flushToDisk: true);
                flushed = file.Position;
            }

            progress(file.Position);
        }
    }

    private static HttpRequestMessage NewRequest(Uri uri, string accept)
    {
        var request = new HttpRequestMessage(HttpMethod.Get, uri);
        request.Headers.UserAgent.ParseAdd(UserAgent);
        request.Headers.Accept.Add(new MediaTypeWithQualityHeaderValue(accept));
        return request;
    }

    private static (UpdateFailure Failure, TimeSpan? RetryAfter) Refusal(HttpResponseMessage response)
    {
        var after = response.Headers.RetryAfter?.Delta;
        var exhausted = response.Headers.TryGetValues("X-RateLimit-Remaining", out var left) && left.FirstOrDefault() == "0";
        if (after is null && exhausted && response.Headers.TryGetValues("X-RateLimit-Reset", out var reset)
            && long.TryParse(reset.FirstOrDefault(), out var seconds) && response.Headers.Date is { } date)
        {
            // By the server's clock, so a wrong clock on the PC does not matter.
            after = TimeSpan.FromSeconds(Math.Clamp(seconds - date.ToUnixTimeSeconds(), 0, 86_400));
        }

        return ((int)response.StatusCode switch
        {
            429 => UpdateFailure.RateLimited,
            403 when exhausted || after is not null => UpdateFailure.RateLimited,
            >= 500 => UpdateFailure.Server,

            // GitHub answers none of the rest for these addresses; a filter does.
            _ => UpdateFailure.Blocked,
        }, after);
    }

    private static async Task<byte[]?> ReadLimitedAsync(HttpContent content, int max, CancellationToken cancel)
    {
        var body = await content.ReadAsStreamAsync(cancel).ConfigureAwait(false);
        using var text = new MemoryStream();
        var buffer = new byte[1 << 16];
        int n;
        while ((n = await body.ReadAsync(buffer, cancel).ConfigureAwait(false)) > 0)
        {
            if (text.Length + n > max)
            {
                return null;
            }

            text.Write(buffer, 0, n);
        }

        return text.ToArray();
    }

    /// <summary>What an exception of a request means; null when it is none of a request's, or the caller cancelled.</summary>
    internal static UpdateFailure? Failure(Exception e, CancellationToken cancel) => e switch
    {
        OperationCanceledException => cancel.IsCancellationRequested ? null : UpdateFailure.Network,
        HttpRequestException { InnerException: AuthenticationException } => UpdateFailure.Blocked,
        HttpRequestException { HttpRequestError: HttpRequestError.SecureConnectionError } => UpdateFailure.Blocked,
        HttpRequestException or HttpIOException => UpdateFailure.Network,
        _ => null,
    };
}
