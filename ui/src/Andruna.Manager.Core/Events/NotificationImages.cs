using System.Security.Cryptography;

namespace Andruna.Manager.Core.Events;

/// <summary>
/// The images of notifications as files, because Windows reads them by
/// address: one file per distinct image, named by its SHA-256. They are
/// deleted once no notification can show them any more.
/// </summary>
public sealed class NotificationImages(string directory)
{
    /// <summary>How long an image is kept after its last use: Windows drops a notification after three days.</summary>
    public static readonly TimeSpan Kept = TimeSpan.FromDays(4);

    /// <summary>The file of <paramref name="image"/> (a PNG or JPEG), or null when it cannot be written.</summary>
    public string? FileOf(byte[] image)
    {
        try
        {
            var extension = image.AsSpan().StartsWith(new byte[] { 0xFF, 0xD8, 0xFF }) ? ".jpg" : ".png";
            var path = Path.Combine(directory, Convert.ToHexStringLower(SHA256.HashData(image)) + extension);
            if (File.Exists(path))
            {
                File.SetLastWriteTimeUtc(path, DateTime.UtcNow);
                return path;
            }

            Directory.CreateDirectory(directory);
            var tmp = path + ".tmp";
            File.WriteAllBytes(tmp, image);
            File.Move(tmp, path, overwrite: true);
            return path;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return null;
        }
    }

    /// <summary>Deletes the images last used more than <see cref="Kept"/> before <paramref name="now"/>.</summary>
    public int DeleteOld(DateTime now)
    {
        var deleted = 0;
        try
        {
            foreach (var file in Directory.Exists(directory) ? Directory.GetFiles(directory) : [])
            {
                if (now - File.GetLastWriteTimeUtc(file) > Kept)
                {
                    File.Delete(file);
                    deleted++;
                }
            }
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            // Tried again at the next start.
        }

        return deleted;
    }
}
