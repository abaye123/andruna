using System.Text;

namespace Andruna.Manager.Core.Events;

/// <summary>
/// Makes text an app supplied fit for a toast's XML (ADR 0207). The toast
/// builder escapes markup, but Windows refuses a payload with characters
/// XML does not have, and one longer than 5 KB; the notification would be
/// lost.
/// </summary>
public static class ToastText
{
    /// <summary>What is left of the 5120 characters beside the toast's own markup and the addresses of its images.</summary>
    public const int Budget = 4000;

    /// <summary>The characters <paramref name="text"/> takes in the XML, escaped.</summary>
    public static int Cost(string text) => text.Sum(Cost);

    private static int Cost(char c) => c switch
    {
        '&' => 5,
        '<' or '>' => 4,
        '"' or '\'' => 6,
        _ => 1,
    };

    /// <summary>
    /// <paramref name="text"/> without characters XML does not have, cut
    /// with an ellipsis when it takes more than <paramref name="most"/>.
    /// </summary>
    public static string Clean(string text, int most)
    {
        var clean = new StringBuilder(text.Length);
        for (var i = 0; i < text.Length; i++)
        {
            var c = text[i];
            if (char.IsHighSurrogate(c) && i + 1 < text.Length && char.IsLowSurrogate(text[i + 1]))
            {
                clean.Append(c).Append(text[++i]);
            }
            else if (char.IsSurrogate(c) || c is '￾' or '￿')
            {
                clean.Append('�');
            }
            else if (!char.IsControl(c) || c is '\n' or '\t')
            {
                clean.Append(c);
            }
            else if (c != '\r')
            {
                clean.Append(' ');
            }
        }

        var all = clean.ToString();
        if (Cost(all) <= most)
        {
            return all;
        }

        var (end, cost) = (0, 1);
        while (end < all.Length && cost + Cost(all[end]) <= most)
        {
            cost += Cost(all[end++]);
        }

        if (end > 0 && char.IsHighSurrogate(all[end - 1]))
        {
            end--;
        }

        return all[..end].TrimEnd() + "…";
    }

    /// <summary>As <see cref="Clean"/>, on one line: a button's title or a text box's label.</summary>
    public static string Line(string text, int most) =>
        Clean(string.Join(' ', text.Split(['\r', '\n', '\t'], StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries)), most);
}
