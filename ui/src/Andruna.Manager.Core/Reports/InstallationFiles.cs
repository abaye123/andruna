using System.Security.Cryptography;
using System.Text;
using System.Text.Json.Serialization;
using System.Text.RegularExpressions;
using Andruna.Manager.Core.Platform;
using Microsoft.Win32.SafeHandles;

namespace Andruna.Manager.Core.Reports;

/// <summary>What the report service takes of installation files (ADR 0266); there is no offer while it takes none.</summary>
public sealed record FilesOffer(long MaxBytes, int MaxFiles, int PartBytes, int Days);

/// <summary>
/// One installation file as the report announces it. <see cref="Md5"/> is the
/// MD5 of the MD5s of its parts, the checksum the storage computes itself.
/// </summary>
public sealed record AnnouncedFile(
    [property: JsonPropertyName("name")] string Name,
    [property: JsonPropertyName("size")] long Size,
    [property: JsonPropertyName("sha256")] string Sha256,
    [property: JsonPropertyName("md5")] string Md5);

/// <summary>
/// The installation files of an app (the base and split APKs in
/// <c>app\&lt;package&gt;</c>, never its data), open for sending: nobody can
/// change them until they are closed, so what is sent is what was announced.
/// </summary>
public sealed partial class InstallationFiles : IDisposable
{
    private readonly List<SafeFileHandle> _handles;

    private InstallationFiles(List<SafeFileHandle> handles, IReadOnlyList<AnnouncedFile> announced, int partBytes)
    {
        _handles = handles;
        Announced = announced;
        PartBytes = partBytes;
    }

    public IReadOnlyList<AnnouncedFile> Announced { get; }

    public int PartBytes { get; }

    public long TotalBytes => Announced.Sum(f => f.Size);

    public int Parts(int file) => (int)((Announced[file].Size + PartBytes - 1) / PartBytes);

    /// <summary>The bytes of part <paramref name="part"/> (from 1).</summary>
    public (SafeFileHandle Handle, long Offset, int Length) Part(int file, int part)
    {
        var offset = (long)(part - 1) * PartBytes;
        return (_handles[file], offset, (int)Math.Min(PartBytes, Announced[file].Size - offset));
    }

    /// <summary>The app's APKs; empty when it has none or the name is no package name (it comes from a command line).</summary>
    public static IReadOnlyList<string> PathsOf(AndrunaPaths paths, string? package) =>
        package is not null && PackageName().IsMatch(package) ? paths.InstalledApks(package) : [];

    [GeneratedRegex(@"^[A-Za-z0-9_]+(\.[A-Za-z0-9_]+)*\z")]
    private static partial Regex PackageName();

    /// <summary>The names and sizes, without reading the files; empty when they cannot be asked.</summary>
    public static IReadOnlyList<AnnouncedFile> List(IReadOnlyList<string> paths)
    {
        try
        {
            var names = Names(paths);
            return paths.Select((p, i) => new AnnouncedFile(names[i], new FileInfo(p).Length, string.Empty, string.Empty)).ToList();
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return [];
        }
    }

    /// <summary>
    /// Opens the files and computes their checksums; <paramref name="progress"/>
    /// gets the bytes read so far. Throws an <see cref="IOException"/> or an
    /// <see cref="UnauthorizedAccessException"/> when one cannot be read.
    /// </summary>
    public static async Task<InstallationFiles> OpenAsync(IReadOnlyList<string> paths, int partBytes, Action<long>? progress = null, CancellationToken cancel = default)
    {
        var handles = new List<SafeFileHandle>();
        try
        {
            var names = Names(paths);
            var announced = new List<AnnouncedFile>();
            var buffer = new byte[1 << 20];
            long done = 0;
            for (var i = 0; i < paths.Count; i++)
            {
                // Deleting stays possible: an update of the app must not fail because of a report.
                var handle = File.OpenHandle(paths[i], FileMode.Open, FileAccess.Read, FileShare.Read | FileShare.Delete, FileOptions.Asynchronous | FileOptions.SequentialScan);
                handles.Add(handle);
                var size = RandomAccess.GetLength(handle);
                using var sha = IncrementalHash.CreateHash(HashAlgorithmName.SHA256);
                using var md5 = IncrementalHash.CreateHash(HashAlgorithmName.MD5);
                using var parts = IncrementalHash.CreateHash(HashAlgorithmName.MD5);
                for (long at = 0; at < size;)
                {
                    var inPart = partBytes - (at % partBytes);
                    var n = await RandomAccess.ReadAsync(handle, buffer.AsMemory(0, (int)Math.Min(buffer.Length, inPart)), at, cancel).ConfigureAwait(false);
                    if (n == 0)
                    {
                        throw new EndOfStreamException(names[i]);
                    }

                    sha.AppendData(buffer, 0, n);
                    md5.AppendData(buffer, 0, n);
                    at += n;
                    if (n == inPart || at == size)
                    {
                        parts.AppendData(md5.GetHashAndReset());
                    }

                    done += n;
                    progress?.Invoke(done);
                }

                announced.Add(new AnnouncedFile(names[i], size, Hex(sha), Hex(parts)));
            }

            return new InstallationFiles(handles, announced, partBytes);
        }
        catch
        {
            handles.ForEach(h => h.Dispose());
            throw;
        }
    }

    private static string Hex(IncrementalHash hash) => Convert.ToHexStringLower(hash.GetHashAndReset());

    /// <summary>File names the service takes, each once: letters, digits, dot, hyphen and underscore, ending in ".apk".</summary>
    private static List<string> Names(IReadOnlyList<string> paths)
    {
        var names = new List<string>();
        foreach (var path in paths)
        {
            var b = new StringBuilder();
            foreach (var c in Path.GetFileNameWithoutExtension(path))
            {
                b.Append(char.IsAsciiLetterOrDigit(c) || c is '.' or '-' or '_' ? c : '_');
            }

            var stem = b.ToString().TrimStart('.', '-', '_');
            stem = stem.Length == 0 ? "file" : stem.Length > 100 ? stem[..100] : stem;
            var name = stem;
            for (var n = 2; names.Contains(name + ".apk"); n++)
            {
                name = $"{stem}-{n}";
            }

            names.Add(name + ".apk");
        }

        return names;
    }

    public void Dispose() => _handles.ForEach(h => h.Dispose());
}
