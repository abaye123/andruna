namespace Andruna.Manager.Core.Settings;

/// <summary>The settings files sysd reads: UTF-8 <c>key=value</c> lines with <c>yes</c> or <c>no</c>.</summary>
internal static class KeyValueFile
{
    /// <summary>The last line of <paramref name="key"/> decides; only <c>yes</c> is on.</summary>
    public static bool IsYes(string text, string key)
    {
        var on = false;
        foreach (var line in text.Split('\n'))
        {
            var kv = line.Split('=', 2);
            if (kv.Length == 2 && kv[0].Trim() == key)
            {
                on = kv[1].Trim() == "yes";
            }
        }

        return on;
    }

    /// <summary>Saves the choice, keeping lines this version does not know.</summary>
    public static void Save(string file, string key, bool on)
    {
        var lines = new List<string>();
        try
        {
            lines.AddRange(File.ReadAllLines(file)
                .Where(l => !l.Split('=', 2)[0].Trim().Equals(key, StringComparison.Ordinal) && l.Trim().Length > 0));
        }
        catch (Exception e) when (e is FileNotFoundException or DirectoryNotFoundException)
        {
        }

        lines.Add($"{key}={(on ? "yes" : "no")}");
        Directory.CreateDirectory(Path.GetDirectoryName(file)!);
        var tmp = file + ".tmp";
        File.WriteAllText(tmp, string.Join('\n', lines) + "\n");
        File.Move(tmp, file, overwrite: true);
    }
}
