using System.IO.Compression;
using System.Security.Cryptography;

namespace Andruna.Manager.Core.Components;

/// <summary>
/// Checks a downloaded package against the signed list and unpacks it: the
/// size and SHA-256 of the whole file before anything in it is read, then
/// exactly the files listed, each no longer than stated and with its SHA-256.
/// </summary>
public static class ComponentUnpacker
{
    /// <summary>Unpacks into <paramref name="folder"/>, which must not exist. After a failure nothing of it stays.</summary>
    public static (ComponentFailure Failure, string? Detail) Unpack(string zip, ComponentPackage package, string folder, CancellationToken cancel)
    {
        var made = false;
        var done = false;
        try
        {
            // Held open from the check to the last byte: nobody can change it in between.
            using var file = new FileStream(zip, FileMode.Open, FileAccess.Read, FileShare.Read, 1 << 20);
            if (file.Length != package.Size)
            {
                return (ComponentFailure.Corrupt, $"{file.Length} bytes, not {package.Size}");
            }

            var hash = Hash(file, null, package.Size, cancel);
            if (hash != package.Sha256)
            {
                return (ComponentFailure.Corrupt, $"SHA-256 {hash}");
            }

            file.Seek(0, SeekOrigin.Begin);
            using var archive = new ZipArchive(file, ZipArchiveMode.Read);
            var listed = package.Contents.ToDictionary(c => c.Name, StringComparer.Ordinal);
            var names = archive.Entries.Select(e => e.FullName).ToList();
            if (names.FirstOrDefault(n => !listed.ContainsKey(n)) is { } extra)
            {
                return (ComponentFailure.BadPackage, $"a file that is not in the list: {extra}");
            }

            if (names.Count != listed.Count || names.Distinct(StringComparer.Ordinal).Count() != listed.Count)
            {
                return (ComponentFailure.BadPackage, "a file is missing or there twice");
            }

            Directory.CreateDirectory(folder);
            made = true;
            foreach (var entry in archive.Entries)
            {
                var expected = listed[entry.FullName];
                using var from = entry.Open();
                using var to = new FileStream(Path.Combine(folder, expected.Name), FileMode.CreateNew, FileAccess.Write, FileShare.None);
                if (Hash(from, to, expected.Size, cancel) != expected.Sha256)
                {
                    return (ComponentFailure.BadPackage, $"{expected.Name} is not the listed file");
                }
            }

            done = true;
            return (ComponentFailure.None, null);
        }
        catch (InvalidDataException e)
        {
            return (ComponentFailure.BadPackage, e.Message);
        }
        catch (IOException e)
        {
            return ((e.HResult & 0xFFFF) is 0x70 or 0x27 ? ComponentFailure.NoSpace : ComponentFailure.Disk, e.Message);
        }
        catch (UnauthorizedAccessException e)
        {
            return (ComponentFailure.Disk, e.Message);
        }
        finally
        {
            if (made && !done)
            {
                try
                {
                    Directory.Delete(folder, recursive: true);
                }
                catch (Exception e) when (e is IOException or UnauthorizedAccessException)
                {
                    // The next install removes it before it starts.
                }
            }
        }
    }

    /// <summary>The SHA-256 of a stream of exactly <paramref name="size"/> bytes, copied on the way; null as soon as there are more, or when there are fewer.</summary>
    internal static string? Hash(Stream from, Stream? to, long size, CancellationToken cancel)
    {
        using var sha = IncrementalHash.CreateHash(HashAlgorithmName.SHA256);
        var buffer = new byte[1 << 17];
        long total = 0;
        int n;
        while ((n = from.Read(buffer)) > 0)
        {
            cancel.ThrowIfCancellationRequested();
            total += n;
            if (total > size)
            {
                return null;
            }

            sha.AppendData(buffer, 0, n);
            to?.Write(buffer, 0, n);
        }

        return total == size ? Convert.ToHexStringLower(sha.GetHashAndReset()) : null;
    }
}
