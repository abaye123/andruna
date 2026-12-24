using System.Text.Json;
using System.Text.Json.Serialization;

namespace Andruna.Manager.Core.Diagnostics;

/// <summary>How the "installed from Google Play" setting was changed (ADR 0174).</summary>
public enum InstallerTrigger
{
    /// <summary>The user tried it from the suggestion dialog.</summary>
    Dialog,

    /// <summary>The user changed it by hand in the app's settings.</summary>
    Setting,
}

/// <summary>Whether the app got past its install-source check after the change.</summary>
public enum InstallerHelped
{
    Unknown,
    Yes,
    No,
}

/// <summary>
/// The automatic report of ADR 0174, exactly the fields the worker's
/// <c>POST /installer</c> takes and nothing else: no user, device or log.
/// </summary>
public sealed record InstallerReportPayload(
    [property: JsonPropertyName("package")] string Package,
    [property: JsonPropertyName("version_code")] long VersionCode,
    [property: JsonPropertyName("cert_sha256")] string CertSha256,
    [property: JsonPropertyName("andruna_version")] string AndrunaVersion,
    [property: JsonPropertyName("trigger")] string Trigger,
    [property: JsonPropertyName("signals")] IReadOnlyList<string> Signals,
    [property: JsonPropertyName("helped")] string Helped)
{
    /// <summary>The worker's path.</summary>
    public const string Path = "installer";

    /// <summary>The signals the worker knows, in its order.</summary>
    public static readonly IReadOnlyList<string> KnownSignals = ["store_intent", "text", "exit"];

    public string ToJson() => JsonSerializer.Serialize(this, WireJson.Options);

    /// <summary>
    /// The payload for a change. <paramref name="signals"/> are kept only
    /// for <see cref="InstallerTrigger.Dialog"/> and only those the worker
    /// knows; the certificate digest is lowercased.
    /// </summary>
    public static InstallerReportPayload Build(
        string package,
        long versionCode,
        string certSha256,
        string andrunaVersion,
        InstallerTrigger trigger,
        IEnumerable<string>? signals,
        InstallerHelped helped)
    {
        var kept = trigger == InstallerTrigger.Dialog && signals is not null
            ? KnownSignals.Where(s => signals.Contains(s, StringComparer.Ordinal)).ToArray()
            : [];
        return new InstallerReportPayload(
            package,
            versionCode,
            certSha256.ToLowerInvariant(),
            andrunaVersion,
            trigger == InstallerTrigger.Dialog ? "dialog" : "setting",
            kept,
            helped switch
            {
                InstallerHelped.Yes => "yes",
                InstallerHelped.No => "no",
                _ => "unknown",
            });
    }
}

/// <summary>
/// Sends installer reports without asking (ADR 0174, disclosed in the
/// terms). A report that cannot be sent now waits in a small file and is
/// tried again at the next start of the manager, at most
/// <see cref="MaxAttempts"/> times in all, then dropped. A report the
/// worker refused (a malformed one, a refused key, its rate limit) is not
/// kept.
/// </summary>
public sealed class InstallerReportQueue(string file, ReportClient? client)
{
    /// <summary>Attempts per report, the first one included.</summary>
    public const int MaxAttempts = 3;

    /// <summary>Reports kept at most; the oldest go first.</summary>
    public const int MaxQueued = 50;

    private static readonly JsonSerializerOptions Json = new() { WriteIndented = false };
    private readonly SemaphoreSlim _lock = new(1, 1);

    /// <summary>One waiting report and the attempts made so far.</summary>
    public sealed record Entry(
        [property: JsonPropertyName("payload")] InstallerReportPayload Payload,
        [property: JsonPropertyName("attempts")] int Attempts);

    /// <summary>
    /// Sends <paramref name="payload"/> now; keeps it for the next start
    /// when the network or the worker failed. Without a configured worker
    /// nothing is sent or kept.
    /// </summary>
    public async Task<SendResult?> SubmitAsync(InstallerReportPayload payload, CancellationToken cancel = default)
    {
        if (client is null)
        {
            return null;
        }

        var result = await client.SendAsync(payload, cancel).ConfigureAwait(false);
        if (Retry(result))
        {
            await _lock.WaitAsync(cancel).ConfigureAwait(false);
            try
            {
                var entries = Read();
                entries.Add(new Entry(payload, 1));
                Write(entries);
            }
            finally
            {
                _lock.Release();
            }
        }

        return result;
    }

    /// <summary>
    /// Tries every waiting report once (at the manager's start). Returns
    /// how many were sent.
    /// </summary>
    public async Task<int> FlushAsync(CancellationToken cancel = default)
    {
        await _lock.WaitAsync(cancel).ConfigureAwait(false);
        try
        {
            var entries = Read();
            if (entries.Count == 0)
            {
                return 0;
            }

            if (client is null)
            {
                Write([]);
                return 0;
            }

            var sent = 0;
            var keep = new List<Entry>();
            foreach (var entry in entries)
            {
                var result = await client.SendAsync(entry.Payload, cancel).ConfigureAwait(false);
                if (result.Ok)
                {
                    sent++;
                }
                else if (Retry(result) && entry.Attempts + 1 < MaxAttempts)
                {
                    keep.Add(entry with { Attempts = entry.Attempts + 1 });
                }
            }

            Write(keep);
            return sent;
        }
        finally
        {
            _lock.Release();
        }
    }

    /// <summary>The reports waiting now (tests and diagnostics).</summary>
    public IReadOnlyList<Entry> Pending() => Read();

    /// <summary>Whether a failed send is worth another attempt later.</summary>
    public static bool Retry(SendResult result) =>
        result.Failure is SendFailure.Network or SendFailure.Timeout or SendFailure.Blocked or SendFailure.Server;

    private List<Entry> Read()
    {
        try
        {
            if (!File.Exists(file))
            {
                return [];
            }

            var entries = new List<Entry>();
            foreach (var line in File.ReadAllLines(file))
            {
                if (line.Length == 0)
                {
                    continue;
                }

                try
                {
                    if (JsonSerializer.Deserialize<Entry>(line, Json) is { Payload: not null } e)
                    {
                        entries.Add(e);
                    }
                }
                catch (JsonException)
                {
                    // A damaged line is dropped; the others still go.
                }
            }

            return entries;
        }
        catch (IOException)
        {
            return [];
        }
        catch (UnauthorizedAccessException)
        {
            return [];
        }
    }

    private void Write(List<Entry> entries)
    {
        try
        {
            if (entries.Count == 0)
            {
                File.Delete(file);
                return;
            }

            Directory.CreateDirectory(System.IO.Path.GetDirectoryName(System.IO.Path.GetFullPath(file))!);
            var lines = entries.Skip(Math.Max(0, entries.Count - MaxQueued)).Select(e => JsonSerializer.Serialize(e, Json));
            var temp = file + ".tmp";
            File.WriteAllLines(temp, lines);
            File.Move(temp, file, overwrite: true);
        }
        catch (IOException)
        {
            // The queue is best effort: a report that cannot be kept is dropped.
        }
        catch (UnauthorizedAccessException)
        {
        }
    }
}
