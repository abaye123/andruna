using System.Text;

namespace Andruna.Manager.Core.Diagnostics;

/// <summary>
/// One part of the log a report carries: its heading (empty: none), its
/// text, and how many characters of the whole it may take when everything
/// is long.
/// </summary>
public sealed record LogPart(string Heading, string Text, int Share);

/// <summary>
/// What of the logs a report carries (ADR 0261). sysd writes one log for
/// itself and every app, so the lines of the reported app are taken out of
/// it by their <c>package=</c> field and get most of the room; the rest is
/// the system's part.
/// </summary>
public static class ReportLogs
{
    /// <summary>An app whose lines the system's part keeps, whichever app is reported: Google services are part of the system here.</summary>
    private const string GoogleServices = "com.google.android.gms";

    /// <summary>
    /// The value of the logfmt field <paramref name="name"/> in
    /// <paramref name="line"/>, or null. Text inside quotes is no field: an
    /// app that prints <c>package=...</c> changes nothing.
    /// </summary>
    public static string? Field(string line, string name)
    {
        var start = 0;
        var quoted = false;
        for (var i = 0; i <= line.Length; i++)
        {
            if (i < line.Length && quoted && line[i] == '\\')
            {
                i++;
            }
            else if (i < line.Length && line[i] == '"')
            {
                quoted = !quoted;
            }
            else if (i == line.Length || (line[i] == ' ' && !quoted))
            {
                if (i - start > name.Length && line[start + name.Length] == '=' && string.CompareOrdinal(line, start, name, 0, name.Length) == 0)
                {
                    return line[(start + name.Length + 1)..i].Trim('"');
                }

                start = i + 1;
            }
        }

        return null;
    }

    /// <summary>
    /// The lines of <paramref name="package"/>, and the system's: those about
    /// no app or what happened to another one, without what other apps
    /// printed. Without a package every line is the system's.
    /// </summary>
    public static (IReadOnlyList<string> App, IReadOnlyList<string> System) Split(IEnumerable<string> lines, string? package)
    {
        var app = new List<string>();
        var system = new List<string>();
        foreach (var line in lines)
        {
            var of = string.IsNullOrEmpty(package) ? null : Field(line, "package");
            if (of is null)
            {
                system.Add(line);
            }
            else if (of == package)
            {
                app.Add(line);
            }
            else if (of == GoogleServices || Field(line, "event") != "app_output")
            {
                system.Add(line);
            }
        }

        return (app, system);
    }

    /// <summary>
    /// The parts under their headings, the newest end of each, at most
    /// <paramref name="max"/> characters together. A part gets its share (less
    /// when <paramref name="max"/> is less than all shares), and what short
    /// parts leave goes to the others, the first one first.
    /// </summary>
    public static string Compose(IReadOnlyList<LogPart> parts, int max)
    {
        var used = parts.Where(p => p.Text.Length > 0).Select(p => (Head: p.Heading.Length > 0 ? $"== {p.Heading} ==\n" : string.Empty, p.Text, p.Share)).ToList();
        var room = max - used.Sum(p => p.Head.Length + 2);
        if (used.Count == 0 || room <= 0)
        {
            return string.Empty;
        }

        var shares = used.Sum(p => (long)p.Share);
        var given = used.Select(p => (int)Math.Min(p.Text.Length, shares <= room ? p.Share : p.Share * (long)room / shares)).ToArray();
        var left = room - given.Sum();
        for (var i = 0; i < given.Length; i++)
        {
            var more = Math.Min(left, used[i].Text.Length - given[i]);
            given[i] += more;
            left -= more;
        }

        var text = new StringBuilder();
        for (var i = 0; i < given.Length; i++)
        {
            if (given[i] > 0)
            {
                text.Append(text.Length > 0 ? "\n\n" : string.Empty).Append(used[i].Head).Append(ReportPayloadBuilder.KeepNewest(used[i].Text, given[i]));
            }
        }

        return text.ToString();
    }
}
