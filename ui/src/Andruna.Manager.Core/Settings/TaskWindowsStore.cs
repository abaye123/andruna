using System.Text;

namespace Andruna.Manager.Core.Settings;

/// <summary>
/// Whether an app's documents open in windows of their own (ADR 0270): the
/// line <c>windows.&lt;package&gt;=one</c> of <c>window-settings.txt</c>, which
/// sysd reads when the app starts (crates/andruna-sysd/src/wm/settings.rs).
/// Without the line they do. The other lines are kept as they are.
/// </summary>
public sealed class TaskWindowsStore(string systemDir)
{
    public string SettingsFile => Path.Combine(systemDir, "window-settings.txt");

    private static string Key(string package) => "windows." + package;

    /// <summary>The app's choice; a missing or unreadable file, or no line, is several windows.</summary>
    public bool Several(string package)
    {
        List<string> lines;
        try
        {
            lines = Lines();
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return true;
        }

        var several = true;
        foreach (var line in lines.Where(l => IsOwn(l, package)))
        {
            several = line[(line.IndexOf('=') + 1)..].Trim() switch
            {
                "one" => false,
                "several" => true,
                _ => several,
            };
        }

        return several;
    }

    /// <summary>
    /// Writes the choice; the file is replaced at once, so sysd never reads half of it. A file that
    /// is there and cannot be read is an error: its other lines would be lost.
    /// </summary>
    public void Save(string package, bool several)
    {
        var text = new StringBuilder();
        foreach (var line in Lines().Where(l => !IsOwn(l, package)))
        {
            text.Append(line).Append('\n');
        }

        if (!several)
        {
            text.Append(Key(package)).Append("=one\n");
        }

        Directory.CreateDirectory(systemDir);
        var temp = SettingsFile + ".tmp";
        File.WriteAllText(temp, text.ToString(), new UTF8Encoding(false));
        File.Move(temp, SettingsFile, overwrite: true);
    }

    private static bool IsOwn(string line, string package) =>
        line.IndexOf('=') is >= 0 and var eq && line[..eq].Trim() == Key(package);

    private List<string> Lines()
    {
        try
        {
            return [.. File.ReadAllLines(SettingsFile)];
        }
        catch (Exception e) when (e is FileNotFoundException or DirectoryNotFoundException)
        {
            return [];
        }
    }
}
