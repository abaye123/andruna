using System.Globalization;
using System.Text;

namespace Andruna.Manager.Core.Settings;

/// <summary>One app's arrow keys as a touch joystick (ADR 0228).</summary>
/// <param name="On">The arrow keys steer a virtual stick (off by default).</param>
/// <param name="Wasd">W, A, S and D steer too.</param>
/// <param name="RadiusPercent">The stick's radius, percent of the app window's shorter side.</param>
public sealed record JoystickChoice(bool On, bool Wasd, int RadiusPercent)
{
    public const int DefaultRadius = 12;
    public const int MinRadius = 2;
    public const int MaxRadius = 50;

    public static JoystickChoice Off { get; } = new(false, false, DefaultRadius);
}

/// <summary>
/// The joystick settings sysd reads (crates/andruna-sysd/src/wm/settings.rs,
/// ADR 0228), in <c>%LOCALAPPDATA%\Andruna\system</c>: the lines
/// <c>joystick.&lt;package&gt;=arrows|arrows_wasd</c> and
/// <c>joystick_radius.&lt;package&gt;=&lt;percent&gt;</c> of
/// <c>window-settings.txt</c> (the other lines are kept as they are), and
/// <c>joystick\&lt;package&gt;.txt</c>, the stick center the user chose in
/// the app's window, which sysd writes and "Reset stick position" deletes.
/// sysd applies a change of the settings file to open windows.
/// </summary>
public sealed class JoystickStore(string systemDir)
{
    public string SettingsFile => Path.Combine(systemDir, "window-settings.txt");

    public string AnchorFile(string package) => Path.Combine(systemDir, "joystick", package + ".txt");

    private static string OnKey(string package) => "joystick." + package;

    private static string RadiusKey(string package) => "joystick_radius." + package;

    /// <summary>The app's choice; a missing or unreadable file, or no line, is off.</summary>
    public JoystickChoice Load(string package)
    {
        var on = false;
        var wasd = false;
        var radius = JoystickChoice.DefaultRadius;
        foreach (var line in ExistingLines())
        {
            var eq = line.IndexOf('=');
            if (eq < 0)
            {
                continue;
            }

            var key = line[..eq].Trim();
            var value = line[(eq + 1)..].Trim();
            if (key == OnKey(package) && value is "arrows" or "arrows_wasd")
            {
                on = true;
                wasd = value == "arrows_wasd";
            }
            else if (key == RadiusKey(package)
                     && int.TryParse(value, NumberStyles.None, CultureInfo.InvariantCulture, out var r)
                     && r is >= JoystickChoice.MinRadius and <= JoystickChoice.MaxRadius)
            {
                radius = r;
            }
        }

        return new JoystickChoice(on, wasd, radius);
    }

    /// <summary>
    /// Writes the app's choice; the file is replaced at once, so sysd never reads half of it.
    /// Off removes the app's lines; the default radius is not written.
    /// </summary>
    public void Save(string package, JoystickChoice choice)
    {
        var radius = Math.Clamp(choice.RadiusPercent, JoystickChoice.MinRadius, JoystickChoice.MaxRadius);
        var own = new List<string>();
        if (choice.On)
        {
            own.Add(OnKey(package) + "=" + (choice.Wasd ? "arrows_wasd" : "arrows"));
            if (radius != JoystickChoice.DefaultRadius)
            {
                own.Add(RadiusKey(package) + "=" + radius.ToString(CultureInfo.InvariantCulture));
            }
        }

        var lines = new List<string>();
        var placed = false;
        foreach (var line in ExistingLines())
        {
            var eq = line.IndexOf('=');
            var key = eq < 0 ? null : line[..eq].Trim();
            if (key == OnKey(package) || key == RadiusKey(package))
            {
                if (!placed)
                {
                    lines.AddRange(own);
                    placed = true;
                }
            }
            else
            {
                lines.Add(line);
            }
        }

        if (!placed)
        {
            lines.AddRange(own);
        }

        Write(lines);
    }

    /// <summary>The user chose the stick's center in the app's window.</summary>
    public bool HasAnchor(string package) => File.Exists(AnchorFile(package));

    /// <summary>
    /// Forgets the chosen center: the stick goes back to the default place. The settings file is
    /// written again, so sysd applies it to an open window.
    /// </summary>
    public void ResetAnchor(string package)
    {
        var file = AnchorFile(package);
        if (File.Exists(file))
        {
            File.Delete(file);
        }

        if (File.Exists(SettingsFile))
        {
            Write(ExistingLines());
        }
    }

    private void Write(List<string> lines)
    {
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
}
