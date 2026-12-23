using System.Text.Json;
using System.Text.RegularExpressions;
using Andruna.Manager.Core.Updates;

namespace Andruna.Manager.Core.Platform;

/// <summary>What an install must turn out to be: the package and the certificate it is signed with.</summary>
public sealed record ExpectedApp(string Package, string SignerSha256);

/// <summary>A release of Aurora Store at its developers' project page.</summary>
public sealed record AuroraRelease(string Version, Uri Apk);

/// <summary>How getting Aurora Store ended: the APK's path, or why there is none.</summary>
public sealed record AuroraResult(UpdateFailure Failure, string? Path = null, string? Detail = null);

/// <summary>
/// Gets Aurora Store when the user asks for it (ADR 0244): the newest release
/// its developers publish at GitLab, with the certificate they state in their
/// README. Andruna ships nothing of it, and asks GitLab only after the click.
/// </summary>
public sealed partial class AuroraStore(HttpClient http, TimeSpan? timeout = null)
{
    /// <summary>The app, signed by its developers (not a build of another store with another key).</summary>
    public static readonly ExpectedApp App = new("com.aurora.store", "4c626157ad02bda3401a7263555f68a79663fc3e13a4d4369a12570941aa280f");

    public const string ProjectPage = "https://gitlab.com/AuroraOSS/AuroraStore";

    /// <summary>The project's public release list, and where the files of its releases are.</summary>
    public static readonly Uri Releases = new("https://gitlab.com/api/v4/projects/6922885/releases?per_page=5");
    private const string Files = "https://gitlab.com/-/project/6922885";

    /// <summary>The APK has about 10 MB; more than this is not it.</summary>
    public const long MaxApk = 100 * 1024 * 1024;
    private const int MaxList = 1024 * 1024;

    private readonly TimeSpan _timeout = timeout ?? UpdateHttp.DefaultTimeout;

    /// <summary>
    /// The newest release with the app for phones; null when the text is not
    /// a release list. The release's description links its files.
    /// </summary>
    public static AuroraRelease? Parse(string json)
    {
        try
        {
            using var doc = JsonDocument.Parse(json);
            if (doc.RootElement.ValueKind != JsonValueKind.Array)
            {
                return null;
            }

            // Newest first, as GitLab lists them.
            foreach (var r in doc.RootElement.EnumerateArray())
            {
                if (r.ValueKind == JsonValueKind.Object
                    && !(r.TryGetProperty("upcoming_release", out var u) && u.ValueKind == JsonValueKind.True)
                    && r.TryGetProperty("description", out var d) && d.ValueKind == JsonValueKind.String
                    && ApkLink().Match(d.GetString()!) is { Success: true } m)
                {
                    return new AuroraRelease(m.Groups["version"].Value, new Uri(Files + m.Groups["path"].Value));
                }
            }
        }
        catch (JsonException)
        {
        }

        return null;
    }

    /// <summary>Downloads the newest release into <paramref name="directory"/>. What it is, sysd checks before the install.</summary>
    /// <param name="directory">An existing directory of the caller's own.</param>
    /// <param name="progress">Told the fraction there is, when the server states the size.</param>
    /// <param name="cancel">Stops it.</param>
    public async Task<AuroraResult> DownloadAsync(string directory, Action<double> progress, CancellationToken cancel)
    {
        using var stall = CancellationTokenSource.CreateLinkedTokenSource(cancel);
        try
        {
            stall.CancelAfter(_timeout);
            string text;
            using (var list = await SendAsync(Releases, stall.Token).ConfigureAwait(false))
            {
                if (Refusal(list) is { } refused)
                {
                    return refused;
                }

                using var body = new MemoryStream();
                if (!await CopyAsync(list, body, MaxList, null, stall).ConfigureAwait(false))
                {
                    return new AuroraResult(UpdateFailure.Blocked, Detail: "the list is too long");
                }

                text = System.Text.Encoding.UTF8.GetString(body.GetBuffer(), 0, (int)body.Length);
            }

            if (Parse(text) is not { } release)
            {
                return new AuroraResult(UpdateFailure.Blocked, Detail: "the answer is not a release list");
            }

            stall.CancelAfter(_timeout);
            using var apk = await SendAsync(release.Apk, stall.Token).ConfigureAwait(false);
            if (Refusal(apk) is { } no)
            {
                return no;
            }

            if (apk.Content.Headers.ContentType?.MediaType is "text/html" or "application/xhtml+xml")
            {
                return new AuroraResult(UpdateFailure.Blocked, Detail: "a page came in place of the file");
            }

            var path = Path.Combine(directory, $"AuroraStore-{release.Version}.apk");
            var file = new FileStream(path, FileMode.CreateNew, FileAccess.Write, FileShare.None, 1 << 16, useAsync: true);
            await using (file.ConfigureAwait(false))
            {
                if (!await CopyAsync(apk, file, MaxApk, progress, stall).ConfigureAwait(false))
                {
                    return new AuroraResult(UpdateFailure.AssetChanged, Detail: "the file is too long");
                }

                if (apk.Content.Headers.ContentLength is { } length && file.Length != length)
                {
                    return new AuroraResult(UpdateFailure.Network, Detail: "the connection ended early");
                }
            }

            return new AuroraResult(UpdateFailure.None, path);
        }
        catch (Exception e) when (UpdateHttp.Failure(e, cancel) is { } f)
        {
            return new AuroraResult(f, Detail: e.Message);
        }
        catch (IOException e)
        {
            var full = (e.HResult & 0xFFFF) is 0x70 or 0x27; // ERROR_DISK_FULL, ERROR_HANDLE_DISK_FULL
            return new AuroraResult(full ? UpdateFailure.NoSpace : UpdateFailure.Disk, Detail: e.Message);
        }
        catch (UnauthorizedAccessException e)
        {
            return new AuroraResult(UpdateFailure.Disk, Detail: e.Message);
        }
    }

    private async Task<HttpResponseMessage> SendAsync(Uri uri, CancellationToken cancel)
    {
        using var request = new HttpRequestMessage(HttpMethod.Get, uri);
        request.Headers.UserAgent.ParseAdd("Andruna");
        return await http.SendAsync(request, HttpCompletionOption.ResponseHeadersRead, cancel).ConfigureAwait(false);
    }

    private static AuroraResult? Refusal(HttpResponseMessage r) => r.IsSuccessStatusCode ? null : new AuroraResult(
        (int)r.StatusCode switch
        {
            429 => UpdateFailure.RateLimited,
            >= 500 => UpdateFailure.Server,

            // Not found is GitLab's own answer; the rest a filter gives.
            404 or 410 => UpdateFailure.Server,
            _ => UpdateFailure.Blocked,
        },
        Detail: $"HTTP {(int)r.StatusCode}");

    /// <summary>Copies at most <paramref name="max"/> bytes, giving up when nothing comes for the timeout; false when there is more.</summary>
    private async Task<bool> CopyAsync(HttpResponseMessage from, Stream to, long max, Action<double>? progress, CancellationTokenSource stall)
    {
        var body = await from.Content.ReadAsStreamAsync(stall.Token).ConfigureAwait(false);
        var length = from.Content.Headers.ContentLength;
        var buffer = new byte[1 << 16];
        long done = 0;
        while (true)
        {
            stall.CancelAfter(_timeout);
            int n;
            try
            {
                n = await body.ReadAsync(buffer, stall.Token).ConfigureAwait(false);
            }
            catch (IOException e)
            {
                // The connection broke; a disk error comes from the write below.
                throw new HttpRequestException(e.Message, e);
            }

            if (n == 0)
            {
                return true;
            }

            done += n;
            if (done > max)
            {
                return false;
            }

            await to.WriteAsync(buffer.AsMemory(0, n), stall.Token).ConfigureAwait(false);
            if (length > 0)
            {
                progress?.Invoke(Math.Min(1, (double)done / length.Value));
            }
        }
    }

    /// <summary>The app's own file; those for other markets and for a system image have a word before the version.</summary>
    [GeneratedRegex(@"\((?<path>/uploads/[0-9a-f]{32}/AuroraStore-(?<version>[0-9]{1,4}(\.[0-9]{1,4}){1,3})\.apk)\)", RegexOptions.CultureInvariant, 1000)]
    private static partial Regex ApkLink();
}
