using System.Text.Json;
using Andruna.Manager.Core.Updates;

namespace Andruna.Manager.Core.Components;

/// <summary>An app of an installed component.</summary>
/// <param name="Package">The package name.</param>
/// <param name="Added">The component brought it. An app the user had before stays when the component is removed.</param>
public sealed record ComponentApp(string Package, bool Added);

/// <summary>An installed component. Its name is kept: the list may be out of reach, or without it, later.</summary>
public sealed record InstalledComponent(string Id, string Version, LocalText Name, IReadOnlyList<ComponentApp> Apps);

/// <summary>A download that is not used up yet: which file, and the ETag its bytes came with.</summary>
public sealed record ComponentDownload(string Id, string Sha256, string? ETag);

/// <summary>What the manager keeps about components between runs.</summary>
public sealed record ComponentState
{
    /// <summary>The highest list seen; an older one is a replay.</summary>
    public long Serial { get; init; }

    public IReadOnlyList<InstalledComponent> Installed { get; init; } = [];

    /// <summary>
    /// An install that began and has not ended, written before each app's
    /// dialog; <c>Added</c> marks the apps that were not there before and were
    /// asked about. It stays when Andruna is stopped in the middle, or when
    /// undoing did not work.
    /// </summary>
    public InstalledComponent? Unfinished { get; init; }

    public ComponentDownload? Download { get; init; }
}

/// <summary>
/// The components' folder, <c>%LOCALAPPDATA%\Andruna\components</c>: the
/// state, a download and its unpacked files. As the updater's, only the user,
/// SYSTEM and administrators have access, so no Android app can change a file
/// between its check and its install.
/// </summary>
public sealed class ComponentFolder(string path) : IDisposable
{
    private static readonly JsonSerializerOptions Options = new() { WriteIndented = true, PropertyNamingPolicy = JsonNamingPolicy.SnakeCaseLower, RespectNullableAnnotations = true };

    private FileStream? _lock;

    public string Path { get; } = path;

    private string StatePath => System.IO.Path.Combine(Path, "state.json");

    /// <summary>Named after the content, so the parts of two files never share a name.</summary>
    public string DownloadPath(string sha256) => System.IO.Path.Combine(Path, sha256[..16] + ".partial");

    public string FilesPath(string sha256) => System.IO.Path.Combine(Path, sha256[..16] + ".files");

    /// <summary>Makes the folder and takes it for this process; false while another manager has it.</summary>
    public bool TryOpen()
    {
        if (_lock is not null)
        {
            return true;
        }

        try
        {
            var dir = Directory.CreateDirectory(Path);
            if (dir.LinkTarget is not null)
            {
                return false;
            }

            dir.SetAccessControl(UpdateFolder.Access());
            _lock = new FileStream(System.IO.Path.Combine(Path, "lock"), FileMode.OpenOrCreate, FileAccess.ReadWrite, FileShare.None);
            return true;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return false;
        }
    }

    /// <summary>
    /// The state; a new one when there is none. A state that cannot be read
    /// throws (<see cref="IOException"/>, <see cref="JsonException"/>): taking
    /// it for empty would forget what is installed.
    /// </summary>
    public ComponentState Load()
    {
        try
        {
            return JsonSerializer.Deserialize<ComponentState>(File.ReadAllBytes(StatePath), Options) ?? throw new JsonException("the state is empty");
        }
        catch (FileNotFoundException)
        {
            return new ComponentState();
        }
    }

    public void Save(ComponentState state)
    {
        var temp = StatePath + ".tmp";
        using (var file = new FileStream(temp, FileMode.Create, FileAccess.Write))
        {
            JsonSerializer.Serialize(file, state, Options);
            file.Flush(flushToDisk: true);
        }

        File.Move(temp, StatePath, overwrite: true);
    }

    /// <summary>The bytes of a download so far.</summary>
    public long DownloadLength(string sha256) => new FileInfo(DownloadPath(sha256)) is { Exists: true } f ? f.Length : 0;

    /// <summary>Removes a package's download.</summary>
    public void DeleteDownload(string sha256) => UpdateFolder.TryDelete(DownloadPath(sha256));

    /// <summary>Removes a package's unpacked files.</summary>
    public void DeleteFiles(string sha256)
    {
        try
        {
            Directory.Delete(FilesPath(sha256), recursive: true);
        }
        catch (DirectoryNotFoundException)
        {
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            // Tried again before the next use.
        }
    }

    public void Dispose() => _lock?.Dispose();
}
