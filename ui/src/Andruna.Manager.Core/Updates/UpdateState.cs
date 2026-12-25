using System.Security.AccessControl;
using System.Security.Principal;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace Andruna.Manager.Core.Updates;

/// <summary>The user's question about a version: which, and when it was last asked.</summary>
public sealed record AskedVersion(string Version, DateTimeOffset At);

/// <summary>
/// A download the user agreed to. The record is the consent: it names one
/// version, and as long as it exists the download continues, also after a
/// restart, unless it is paused.
/// </summary>
/// <param name="Release">The version agreed to.</param>
/// <param name="AllowMetered">The user agreed to download it on a metered network.</param>
public sealed record UpdateDownload(UpdateRelease Release, bool AllowMetered)
{
    /// <summary>The ETag the partial file's bytes came with.</summary>
    public string? ETag { get; init; }

    public bool Paused { get; init; }

    /// <summary>How often the whole file arrived and was not the published one.</summary>
    public int CorruptCount { get; init; }
}

/// <summary>A downloaded and verified installer.</summary>
public sealed record ReadyUpdate(UpdateRelease Release)
{
    /// <summary>The dialog for it was shown.</summary>
    public bool Prompted { get; init; }

    /// <summary>The user chose "Update when Andruna closes".</summary>
    public bool AtClose { get; init; }
}

/// <summary>An installer that was started, until the next look at how it ended.</summary>
public sealed record InstallAttempt(string Version, string From, int ProcessId, long StartedTicks);

/// <summary>How the last update ended, until the user has seen it.</summary>
public sealed record InstallOutcomeNotice(string Version, UpdateFailure Failure);

/// <summary>What the updater keeps between runs of the program.</summary>
public sealed record UpdateState
{
    /// <summary>GitHub's ETag for the release list in <see cref="Releases"/>, and the program version it was filtered for.</summary>
    public string? ETag { get; init; }

    public string? ETagVersion { get; init; }

    public IReadOnlyList<UpdateRelease> Releases { get; init; } = [];

    /// <summary>The last check that got an answer.</summary>
    public DateTimeOffset? LastCheck { get; init; }

    public DateTimeOffset? NextCheck { get; init; }

    public int FailedChecks { get; init; }

    public UpdateFailure CheckFailure { get; init; }

    public AskedVersion? Asked { get; init; }

    public string? Skipped { get; init; }

    public UpdateDownload? Download { get; init; }

    public ReadyUpdate? Ready { get; init; }

    /// <summary>SHA-256 digests of installers that failed the signature check; they are not offered again.</summary>
    public IReadOnlyList<string> Refused { get; init; } = [];

    /// <summary>Why the last download or installation did not work, until the next one starts.</summary>
    public UpdateFailure Failure { get; init; }

    public InstallAttempt? Installing { get; init; }

    public InstallOutcomeNotice? Notice { get; init; }
}

/// <summary>
/// The updater's folder, <c>%LOCALAPPDATA%\Andruna\updates</c>: the state,
/// the partial file, the verified installer and the installer's result.
/// Only the user, SYSTEM and administrators have access, so an Android app
/// (an AppContainer) can neither read nor replace anything in it.
/// </summary>
public sealed class UpdateFolder(string path)
{
    private static readonly JsonSerializerOptions Options = new()
    {
        WriteIndented = true,
        PropertyNamingPolicy = JsonNamingPolicy.SnakeCaseLower,
        Converters = { new JsonStringEnumConverter(JsonNamingPolicy.SnakeCaseLower, allowIntegerValues: false) },
    };

    public string Path { get; } = path;

    private string StatePath => System.IO.Path.Combine(Path, "state.json");

    private string LockPath => System.IO.Path.Combine(Path, "lock");

    /// <summary>Written by the installer next to itself (installer/README.md, "Updates").</summary>
    public string ResultPath => System.IO.Path.Combine(Path, "result.ini");

    /// <summary>Named after the content, so the parts of two files never share a name.</summary>
    public string PartialPath(UpdateAsset asset) => System.IO.Path.Combine(Path, asset.Sha256[..16] + ".partial");

    public string InstallerPath(UpdateAsset asset) => System.IO.Path.Combine(Path, asset.Sha256[..16] + "-setup.exe");

    /// <summary>
    /// Makes the folder and takes it for this process; null while another
    /// manager of the same user (a second Windows session) has it.
    /// </summary>
    public FileStream? TryOpen()
    {
        try
        {
            var dir = Directory.CreateDirectory(Path);
            if (dir.LinkTarget is not null)
            {
                return null;
            }

            dir.SetAccessControl(Access());
            return new FileStream(LockPath, FileMode.OpenOrCreate, FileAccess.ReadWrite, FileShare.None);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return null;
        }
    }

    /// <summary>Only the user, SYSTEM and administrators, inherited by what is inside.</summary>
    internal static DirectorySecurity Access()
    {
        using var identity = WindowsIdentity.GetCurrent();
        var security = new DirectorySecurity();
        security.SetAccessRuleProtection(isProtected: true, preserveInheritance: false);
        foreach (var sid in new[]
                 {
                     identity.User!,
                     new SecurityIdentifier(WellKnownSidType.LocalSystemSid, null),
                     new SecurityIdentifier(WellKnownSidType.BuiltinAdministratorsSid, null),
                 })
        {
            security.AddAccessRule(new FileSystemAccessRule(
                sid, FileSystemRights.FullControl, InheritanceFlags.ContainerInherit | InheritanceFlags.ObjectInherit, PropagationFlags.None, AccessControlType.Allow));
        }

        return security;
    }

    public UpdateState Load()
    {
        try
        {
            return JsonSerializer.Deserialize<UpdateState>(File.ReadAllBytes(StatePath), Options) ?? new UpdateState();
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException)
        {
            return new UpdateState();
        }
    }

    public void Save(UpdateState state)
    {
        var temp = StatePath + ".tmp";
        using (var file = new FileStream(temp, FileMode.Create, FileAccess.Write))
        {
            JsonSerializer.Serialize(file, state, Options);
            file.Flush(flushToDisk: true);
        }

        File.Move(temp, StatePath, overwrite: true);
    }

    /// <summary>The bytes of the partial file so far.</summary>
    public long PartialLength(UpdateAsset asset)
    {
        var file = new FileInfo(PartialPath(asset));
        return file.Exists ? file.Length : 0;
    }

    /// <summary>The installer's own word on how it ended: <c>status=</c> of result.ini, or null.</summary>
    public string? ReadResult()
    {
        try
        {
            return File.ReadLines(ResultPath).Select(l => l.Trim())
                .Where(l => l.StartsWith("status=", StringComparison.OrdinalIgnoreCase)).Select(l => l[7..].Trim()).FirstOrDefault();
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return null;
        }
    }

    /// <summary>Deletes every file the state does not need: broken, replaced and installed ones.</summary>
    public void CleanUp(UpdateState state)
    {
        var keep = new HashSet<string>(StringComparer.OrdinalIgnoreCase) { StatePath, LockPath };
        if (state.Download is { } d)
        {
            keep.Add(PartialPath(d.Release.Asset));
        }

        if (state.Ready is { } r)
        {
            keep.Add(InstallerPath(r.Release.Asset));
        }

        if (state.Installing is not null)
        {
            keep.Add(ResultPath);
        }

        try
        {
            foreach (var file in Directory.EnumerateFiles(Path).Where(f => !keep.Contains(f)).ToList())
            {
                TryDelete(file);
            }
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            // Tried again at the next start.
        }
    }

    public static void TryDelete(string file)
    {
        try
        {
            File.Delete(file);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            // CleanUp tries again at the next start.
        }
    }
}
