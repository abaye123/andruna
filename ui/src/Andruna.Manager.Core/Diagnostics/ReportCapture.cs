using System.Text.RegularExpressions;
using Andruna.Manager.Core.Platform;

namespace Andruna.Manager.Core.Diagnostics;

/// <summary>
/// The picture of an app's window that sysd took when the user chose
/// "Report a problem" on it (ADR 0261). The command line says which:
/// <c>--capture &lt;id&gt;</c> names <c>diagnostics\report-capture\&lt;id&gt;.png</c>,
/// <c>protected</c> that the app does not allow pictures of its window,
/// anything else that there is none.
/// </summary>
public static partial class ReportCapture
{
    /// <summary>The app's window may not be captured (FLAG_SECURE).</summary>
    public const string Protected = "protected";

    /// <summary>A file nobody took within this time is deleted.</summary>
    public static readonly TimeSpan Stale = TimeSpan.FromMinutes(5);

    [GeneratedRegex("^[0-9a-f]{32}$")]
    private static partial Regex Id();

    public static string Folder(AndrunaPaths paths) => Path.Combine(paths.Diagnostics, "report-capture");

    /// <summary>
    /// The picture <paramref name="id"/> names, which is then no longer on
    /// disk; null when the id is none or the file cannot be read. Files left
    /// by a manager that never came are deleted as well.
    /// </summary>
    public static byte[]? Take(AndrunaPaths paths, string? id)
    {
        byte[]? picture = null;
        var folder = Folder(paths);
        if (id is not null && Id().IsMatch(id))
        {
            var file = Path.Combine(folder, id + ".png");
            try
            {
                if (new FileInfo(file) is { Exists: true, Length: <= ReportPictures.MaxSourceBytes })
                {
                    picture = File.ReadAllBytes(file);
                }
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                // No picture: the page says so.
            }

            Delete(file);
        }

        if (Directory.Exists(folder))
        {
            foreach (var file in Directory.GetFiles(folder, "*.png"))
            {
                if (Id().IsMatch(Path.GetFileNameWithoutExtension(file)) && DateTime.UtcNow - File.GetLastWriteTimeUtc(file) > Stale)
                {
                    Delete(file);
                }
            }
        }

        return picture;
    }

    private static void Delete(string file)
    {
        try
        {
            File.Delete(file);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            // Tried again with the next report.
        }
    }
}
