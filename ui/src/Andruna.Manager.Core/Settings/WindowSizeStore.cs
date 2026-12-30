using System.Text;

namespace Andruna.Manager.Core.Settings;

/// <summary>
/// The size an app's window opens at (ADR 0109), in the order the settings
/// lists show them.
/// </summary>
public enum WindowSizePreset
{
    PhonePortrait,
    PhoneLandscape,
    TabletPortrait,
    TabletLandscape,
    Large,
}

/// <summary>
/// Which way two fingers on a touchpad move to go back (ADR 0290), in the
/// order the settings list shows them.
/// </summary>
public enum SwipeBack
{
    Off,
    Left,
    Right,
}

/// <summary>
/// The window choices: a default preset, remembering, per-app presets, and
/// whether title bars take the app's color (ADR 0166).
/// </summary>
public sealed record WindowSizeChoices(WindowSizePreset Default, bool Remember, IReadOnlyDictionary<string, WindowSizePreset> Apps)
{
    /// <summary>
    /// The title bar takes the app's color (the default); false: the Windows
    /// style. sysd applies a change to open windows.
    /// </summary>
    public bool AppTitleBar { get; init; } = true;

    /// <summary>
    /// The two-finger touchpad swipe that goes back. sysd applies a change to
    /// open windows.
    /// </summary>
    public SwipeBack SwipeBack { get; init; }

    /// <summary>
    /// Closing an app's last window ends the app (ADR 0291) instead of
    /// keeping it for a while. sysd reads it at each close.
    /// </summary>
    public bool CloseEndsApp { get; init; }

    public static WindowSizeChoices Defaults { get; } = new(WindowSizePreset.PhonePortrait, true, new Dictionary<string, WindowSizePreset>());

    /// <summary>The preset chosen for one app, or null when it uses the default.</summary>
    public WindowSizePreset? For(string package) => Apps.TryGetValue(package, out var p) ? p : null;
}

/// <summary>
/// The window size settings sysd reads when it opens an app's window
/// (crates/andruna-sysd/src/wm/settings.rs, ADR 0109), in
/// <c>%LOCALAPPDATA%\Andruna\system</c>: <c>window-settings.txt</c>
/// (written here; it also holds the title bar choice, ADR 0166) and <c>window-sizes\&lt;package&gt;.txt</c>, the size and
/// position sysd saved for an app, which "Reset saved size" deletes.
/// </summary>
public sealed class WindowSizeStore(string systemDir)
{
    public string SettingsFile => Path.Combine(systemDir, "window-settings.txt");

    public string SavedFile(string package) => Path.Combine(systemDir, "window-sizes", package + ".txt");

    /// <summary>The name of a preset in the settings file.</summary>
    public static string Name(WindowSizePreset p) => p switch
    {
        WindowSizePreset.PhonePortrait => "phone_portrait",
        WindowSizePreset.PhoneLandscape => "phone_landscape",
        WindowSizePreset.TabletPortrait => "tablet_portrait",
        WindowSizePreset.TabletLandscape => "tablet_landscape",
        _ => "large",
    };

    public static WindowSizePreset? Parse(string name) =>
        Enum.GetValues<WindowSizePreset>().Cast<WindowSizePreset?>().FirstOrDefault(p => Name(p!.Value) == name.Trim());

    /// <summary>The current choices; a missing or unreadable file gives the defaults.</summary>
    public WindowSizeChoices Load()
    {
        string text;
        try
        {
            text = File.ReadAllText(SettingsFile);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return WindowSizeChoices.Defaults;
        }

        var preset = WindowSizePreset.PhonePortrait;
        var remember = true;
        var appTitleBar = true;
        var swipeBack = SwipeBack.Off;
        var closeEndsApp = false;
        var apps = new Dictionary<string, WindowSizePreset>(StringComparer.Ordinal);
        foreach (var line in text.Split('\n'))
        {
            var eq = line.IndexOf('=');
            if (eq < 0)
            {
                continue;
            }

            var key = line[..eq].Trim();
            var value = line[(eq + 1)..].Trim();
            if (key == "default" && Parse(value) is { } d)
            {
                preset = d;
            }
            else if (key == "remember" && value is "yes" or "no")
            {
                remember = value == "yes";
            }
            else if (key == "titlebar" && value is "app" or "windows")
            {
                appTitleBar = value == "app";
            }
            else if (key == "swipe_back" && value is "off" or "left" or "right")
            {
                swipeBack = value switch
                {
                    "left" => SwipeBack.Left,
                    "right" => SwipeBack.Right,
                    _ => SwipeBack.Off,
                };
            }
            else if (key == "close_ends_app" && value is "yes" or "no")
            {
                closeEndsApp = value == "yes";
            }
            else if (key.StartsWith("app.", StringComparison.Ordinal) && key.Length > 4 && Parse(value) is { } a)
            {
                apps[key[4..]] = a;
            }
        }

        return new WindowSizeChoices(preset, remember, apps) { AppTitleBar = appTitleBar, SwipeBack = swipeBack, CloseEndsApp = closeEndsApp };
    }

    /// <summary>
    /// Writes the choices; the file is replaced at once, so sysd never reads half of it.
    /// Lines this store does not own (other settings such as <c>window_owner</c>, comments)
    /// are kept as they were, in order; the choices take the place of their old lines.
    /// </summary>
    public void Save(WindowSizeChoices choices)
    {
        var settings = new (string Key, string Line)[]
        {
            ("default", "default=" + Name(choices.Default)),
            ("remember", "remember=" + (choices.Remember ? "yes" : "no")),
            ("titlebar", "titlebar=" + (choices.AppTitleBar ? "app" : "windows")),
            ("swipe_back", "swipe_back=" + choices.SwipeBack switch
            {
                SwipeBack.Left => "left",
                SwipeBack.Right => "right",
                _ => "off",
            }),
            ("close_ends_app", "close_ends_app=" + (choices.CloseEndsApp ? "yes" : "no")),
        };
        var apps = choices.Apps.OrderBy(a => a.Key, StringComparer.Ordinal)
            .Select(a => "app." + a.Key + "=" + Name(a.Value))
            .ToList();

        var lines = new List<string>();
        var written = new HashSet<string>(StringComparer.Ordinal);
        foreach (var line in ExistingLines())
        {
            var eq = line.IndexOf('=');
            var key = eq < 0 ? null : line[..eq].Trim();
            if (key is not null && settings.FirstOrDefault(s => s.Key == key) is { Line: not null } setting)
            {
                if (written.Add(key))
                {
                    lines.Add(setting.Line);
                }
            }
            else if (key is not null && key.StartsWith("app.", StringComparison.Ordinal))
            {
                if (written.Add("app."))
                {
                    lines.AddRange(apps);
                }
            }
            else
            {
                lines.Add(line);
            }
        }

        foreach (var (key, line) in settings)
        {
            if (written.Add(key))
            {
                lines.Add(line);
            }
        }

        if (written.Add("app."))
        {
            lines.AddRange(apps);
        }

        var text = new StringBuilder();
        foreach (var line in lines)
        {
            text.Append(line).Append('\n');
        }

        Directory.CreateDirectory(systemDir);
        var temp = SettingsFile + ".tmp";
        File.WriteAllText(temp, text.ToString(), new UTF8Encoding(false));
        File.Move(temp, SettingsFile, overwrite: true);
    }

    /// <summary>The settings file's lines without line ends; none when it is missing or unreadable.</summary>
    private List<string> ExistingLines()
    {
        string text;
        try
        {
            text = File.ReadAllText(SettingsFile);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return [];
        }

        var lines = text.Split('\n').Select(l => l.TrimEnd('\r')).ToList();
        if (lines.Count > 0 && lines[^1].Length == 0)
        {
            lines.RemoveAt(lines.Count - 1);
        }

        return lines;
    }

    /// <summary>Sets one app's preset (null: the default) and forgets its saved size.</summary>
    public void SetApp(string package, WindowSizePreset? preset)
    {
        var current = Load();
        var apps = new Dictionary<string, WindowSizePreset>(current.Apps, StringComparer.Ordinal);
        if (preset is { } p)
        {
            apps[package] = p;
        }
        else
        {
            apps.Remove(package);
        }

        Save(current with { Apps = apps });
        ResetSaved(package);
    }

    /// <summary>
    /// The files with the places of the app's windows: the first one's and, for the further ones
    /// (ADR 0270), <c>&lt;package&gt;@2.txt</c> and on.
    /// </summary>
    private IEnumerable<string> SavedFiles(string package)
    {
        var dir = Path.GetDirectoryName(SavedFile(package))!;
        return Directory.Exists(dir)
            ? Directory.GetFiles(dir, "*.txt").Where(f =>
                Path.GetFileNameWithoutExtension(f) is var name
                && (name == package || name.StartsWith(package + "@", StringComparison.Ordinal)))
            : [];
    }

    /// <summary>Whether sysd saved a size and position for a window of the app.</summary>
    public bool HasSaved(string package) => SavedFiles(package).Any();

    /// <summary>Forgets the app's saved sizes: its next windows open at its preset.</summary>
    public void ResetSaved(string package)
    {
        foreach (var file in SavedFiles(package).ToList())
        {
            File.Delete(file);
        }
    }
}
