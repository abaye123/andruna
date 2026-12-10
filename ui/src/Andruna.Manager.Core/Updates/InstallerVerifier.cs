using System.Diagnostics;
using System.Security.Cryptography;

namespace Andruna.Manager.Core.Updates;

/// <summary>A verified installer, held open so nobody can change it; or why it was refused.</summary>
public sealed record VerifiedInstaller(FileStream? Held, UpdateFailure Failure, string? Detail = null) : IDisposable
{
    public void Dispose() => Held?.Dispose();
}

/// <summary>
/// Decides whether a downloaded installer may run (ADR 0193): the size and
/// SHA-256 GitHub states, an unbroken signature by a pinned certificate, and
/// the signed version resource naming Andruna and the version offered. The
/// last one keeps an old, rightly signed installer from being passed off as
/// a new version.
/// </summary>
public static class InstallerVerifier
{
    /// <summary>
    /// Opens the file so that nobody can write, replace or delete it while
    /// the result is not disposed, and verifies it. The caller keeps the
    /// result until the installer runs.
    /// </summary>
    public static async Task<VerifiedInstaller> OpenAsync(string path, UpdateRelease release, UpdateSource source, CancellationToken cancel = default)
    {
        FileStream? file = null;
        try
        {
            // Not an asynchronous handle: WinVerifyTrust reads through it too.
            file = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.Read, 1 << 20, FileOptions.SequentialScan);
            var (failure, detail) = await VerifyAsync(file, path, release, source, cancel).ConfigureAwait(false);
            if (failure == UpdateFailure.None)
            {
                var held = new VerifiedInstaller(file, UpdateFailure.None);
                file = null;
                return held;
            }

            return new VerifiedInstaller(null, failure, detail);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return new VerifiedInstaller(null, UpdateFailure.Disk, e.Message);
        }
        finally
        {
            file?.Dispose();
        }
    }

    private static async Task<(UpdateFailure Failure, string? Detail)> VerifyAsync(FileStream file, string path, UpdateRelease release, UpdateSource source, CancellationToken cancel)
    {
        if (file.Length != release.Asset.Size)
        {
            return (UpdateFailure.Corrupt, $"{file.Length} bytes, not {release.Asset.Size}");
        }

        var hash = Convert.ToHexStringLower(await SHA256.HashDataAsync(file, cancel).ConfigureAwait(false));
        if (!string.Equals(hash, release.Asset.Sha256, StringComparison.OrdinalIgnoreCase))
        {
            return (UpdateFailure.Corrupt, $"SHA-256 {hash}");
        }

        file.Seek(0, SeekOrigin.Begin);
        var signature = Authenticode.Check(path, file.SafeFileHandle);
        if (!signature.IsIntact)
        {
            return (UpdateFailure.Untrusted, $"signature status 0x{signature.Status:X8}");
        }

        if (!source.Signers.Any(s => string.Equals(s.Thumbprint, signature.Thumbprint, StringComparison.OrdinalIgnoreCase)
                                     && string.Equals(s.Sha256, signature.Sha256, StringComparison.OrdinalIgnoreCase)))
        {
            return (UpdateFailure.Untrusted, $"signed by {signature.Thumbprint}");
        }

        var info = FileVersionInfo.GetVersionInfo(path);
        return info.ProductName?.Trim() == UpdateSource.ProductName
               && SemVersion.Parse(info.ProductVersion?.Trim()) is { } v && v.Equals(SemVersion.Parse(release.Version))
            ? (UpdateFailure.None, null)
            : (UpdateFailure.Untrusted, $"the file is {info.ProductName} {info.ProductVersion}, not {UpdateSource.ProductName} {release.Version}");
    }
}
