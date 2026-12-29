using System.Net;
using System.Text;

namespace Andruna.Manager.Core.Reports;

public enum MdKind
{
    Paragraph,
    Heading,
    Quote,
    ListItem,
    Code,
    Table,

    /// <summary>A part that is folded in; <see cref="MdBlock.Children"/> is what is in it.</summary>
    Details,
}

/// <summary>A piece of text. <see cref="Link"/>: where a click may lead; <see cref="IsPicture"/>: it is the address of a picture.</summary>
public sealed record MdInline(string Text)
{
    public bool Bold { get; init; }

    public bool Italic { get; init; }

    public bool Code { get; init; }

    public Uri? Link { get; init; }

    public bool IsPicture { get; init; }
}

public sealed record MdBlock(MdKind Kind)
{
    public IReadOnlyList<MdInline> Text { get; init; } = [];

    /// <summary>"1." or a bullet, for a list item.</summary>
    public string Marker { get; init; } = string.Empty;

    /// <summary>The cells of a table, row by row.</summary>
    public IReadOnlyList<IReadOnlyList<IReadOnlyList<MdInline>>> Rows { get; init; } = [];

    public IReadOnlyList<MdBlock> Children { get; init; } = [];

    public string Plain => string.Concat(Text.Select(t => t.Text));
}

/// <summary>
/// The small part of Markdown the report center shows (ADR 0266). What
/// strangers wrote on GitHub goes in; text with a few attributes comes out:
/// no HTML, nothing that loads by itself, no characters that turn the
/// direction of the text around it. What it does not know stays plain text.
/// The work is bounded by the length of the text.
/// </summary>
public static class SafeMarkdown
{
    /// <summary>GitHub's own limit of a text.</summary>
    public const int MaxLength = 65_536;

    private const int MaxBlocks = 1500;
    private const int MaxDepth = 3;

    public static IReadOnlyList<MdBlock> Parse(string text)
    {
        text = Clean(text.Length > MaxLength ? text[..MaxLength] : text);
        text = WithoutComments(text);
        var lines = text.Split('\n');
        var at = 0;
        var left = MaxBlocks;
        return Blocks(lines, ref at, ref left, 0);
    }

    /// <summary>
    /// The same text with nothing in it to click: a link's address stands
    /// beside its words. Pictures stay, which open nothing.
    /// </summary>
    public static IReadOnlyList<MdBlock> WithoutLinks(IReadOnlyList<MdBlock> blocks)
    {
        static MdInline Plain(MdInline i)
        {
            if (i.Link is not { } link || i.IsPicture)
            {
                return i;
            }

            var address = Shown(link);
            return i with { Text = i.Text == address ? address : $"{i.Text} ({address})", Link = null };
        }

        static IReadOnlyList<MdInline> Line(IReadOnlyList<MdInline> text) => text.Select(Plain).ToList();

        return blocks.Select(b => b with
        {
            Text = Line(b.Text),
            Rows = b.Rows.Select(r => (IReadOnlyList<IReadOnlyList<MdInline>>)r.Select(Line).ToList()).ToList(),
            Children = WithoutLinks(b.Children),
        }).ToList();
    }

    /// <summary>One line of a stranger's text (a title, a name), safe to put into a sentence.</summary>
    public static string Line(string? text, int max = 300)
    {
        var line = Clean(text ?? string.Empty).Replace('\n', ' ').Replace('\t', ' ').Trim();
        if (line.Length <= max)
        {
            return line;
        }

        var end = char.IsHighSurrogate(line[max - 1]) ? max - 1 : max;
        return line[..end] + "...";
    }

    /// <summary>Line ends made one kind; control characters and those that steer the direction of text dropped.</summary>
    public static string Clean(string text)
    {
        var b = new StringBuilder(text.Length);
        foreach (var c in text.Replace("\r\n", "\n", StringComparison.Ordinal).Replace('\r', '\n'))
        {
            if (c is '\n' or '\t' || !(char.IsControl(c) || c is >= '\u202A' and <= '\u202E' or >= '\u2066' and <= '\u2069' or '\u2028' or '\u2029' or '\uFFF9' or '\uFFFA' or '\uFFFB'))
            {
                b.Append(c);
            }
        }

        return b.ToString();
    }

    private static string WithoutComments(string text)
    {
        var b = new StringBuilder(text.Length);
        var at = 0;
        while (text.IndexOf("<!--", at, StringComparison.Ordinal) is >= 0 and var start)
        {
            var end = text.IndexOf("-->", start + 4, StringComparison.Ordinal);
            if (end < 0)
            {
                break;
            }

            b.Append(text, at, start - at);
            at = end + 3;
        }

        return b.Append(text, at, text.Length - at).ToString();
    }

    private static List<MdBlock> Blocks(string[] lines, ref int at, ref int left, int depth)
    {
        var blocks = new List<MdBlock>();
        var paragraph = new List<string>();
        void EndParagraph()
        {
            if (paragraph.Count > 0)
            {
                blocks.Add(new MdBlock(MdKind.Paragraph) { Text = Inlines(string.Join('\n', paragraph)) });
                paragraph.Clear();
            }
        }

        for (; at < lines.Length; at++)
        {
            var line = lines[at];
            var t = line.Trim();
            if (--left <= 0)
            {
                // Far more lines than a report has: the rest as it is.
                EndParagraph();
                blocks.Add(new MdBlock(MdKind.Code) { Text = [new MdInline(string.Join('\n', lines[at..]))] });
                at = lines.Length;
                return blocks;
            }

            if (t.Length == 0)
            {
                EndParagraph();
            }
            else if (t.StartsWith("```", StringComparison.Ordinal) || t.StartsWith("~~~", StringComparison.Ordinal))
            {
                EndParagraph();
                var fence = t[..t.TakeWhile(c => c == t[0]).Count()];
                var code = new List<string>();
                for (at++; at < lines.Length && !(lines[at].Trim() is var e && e.StartsWith(fence, StringComparison.Ordinal) && e.All(c => c == fence[0])); at++)
                {
                    code.Add(lines[at]);
                }

                blocks.Add(new MdBlock(MdKind.Code) { Text = [new MdInline(string.Join('\n', code))] });
            }
            else if (Tag(t, "details") is { } opened && depth < MaxDepth)
            {
                EndParagraph();
                blocks.Add(Details(lines, ref at, ref left, depth, opened));
            }
            else if (t.StartsWith("</details>", StringComparison.OrdinalIgnoreCase))
            {
                EndParagraph();
                if (depth > 0)
                {
                    return blocks;
                }
            }
            else if (Heading(t) is { } heading)
            {
                EndParagraph();
                blocks.Add(new MdBlock(MdKind.Heading) { Text = Inlines(heading) });
            }
            else if (t is "---" or "***" or "___")
            {
                EndParagraph();
            }
            else if (t[0] == '>')
            {
                EndParagraph();
                var quote = new List<string>();
                for (; at < lines.Length && lines[at].TrimStart() is ['>', ..] and var q; at++)
                {
                    quote.Add(q.TrimStart('>', ' '));
                }

                at--;
                blocks.Add(new MdBlock(MdKind.Quote) { Text = Inlines(string.Join('\n', quote)) });
            }
            else if (t[0] == '|' && at + 1 < lines.Length && IsRule(lines[at + 1]))
            {
                EndParagraph();
                var rows = new List<IReadOnlyList<IReadOnlyList<MdInline>>>();
                void Row(string row)
                {
                    var cells = Cells(row).Select(c => (IReadOnlyList<MdInline>)Inlines(c)).ToList();
                    if (cells.Any(c => c.Count > 0))
                    {
                        rows.Add(cells);
                    }
                }

                Row(t);
                for (at += 2; at < lines.Length && lines[at].Trim() is ['|', ..] and var row; at++)
                {
                    Row(row);
                }

                at--;
                blocks.Add(new MdBlock(MdKind.Table) { Rows = rows });
            }
            else if (ListItem(t) is var (marker, item))
            {
                EndParagraph();
                blocks.Add(new MdBlock(MdKind.ListItem) { Marker = marker, Text = Inlines(item) });
            }
            else
            {
                paragraph.Add(t);
            }
        }

        EndParagraph();
        return blocks;
    }

    private static MdBlock Details(string[] lines, ref int at, ref int left, int depth, string rest)
    {
        // <summary> stands on the same line or on the next one.
        if (rest.Length == 0 && at + 1 < lines.Length && Tag(lines[at + 1].Trim(), "summary") is not null)
        {
            rest = lines[++at].Trim();
        }

        var title = string.Empty;
        if (Tag(rest, "summary") is { } summary)
        {
            var end = summary.IndexOf("</summary>", StringComparison.OrdinalIgnoreCase);
            title = end >= 0 ? summary[..end] : summary;
        }

        at++;
        var children = Blocks(lines, ref at, ref left, depth + 1);
        return new MdBlock(MdKind.Details) { Text = Inlines(title.Trim()), Children = children };
    }

    /// <summary>What stands after an opening tag at the start of <paramref name="t"/>, or null.</summary>
    private static string? Tag(string t, string name)
    {
        if (!t.StartsWith("<" + name, StringComparison.OrdinalIgnoreCase) || t.Length <= name.Length + 1 || t[name.Length + 1] is not ('>' or ' '))
        {
            return null;
        }

        var end = t.IndexOf('>', StringComparison.Ordinal);
        return end < 0 ? null : t[(end + 1)..].Trim();
    }

    private static string? Heading(string t)
    {
        var n = 0;
        while (n < t.Length && t[n] == '#')
        {
            n++;
        }

        return n is >= 1 and <= 6 && n < t.Length && t[n] == ' ' ? t[n..].Trim().TrimEnd('#').TrimEnd() : null;
    }

    private static (string Marker, string Item)? ListItem(string t)
    {
        if (t.Length > 2 && t[0] is '-' or '*' or '+' && t.Length > 2 && t[1] == ' ')
        {
            return ("\u2022", t[2..].Trim());
        }

        var n = 0;
        while (n < t.Length && n < 9 && char.IsAsciiDigit(t[n]))
        {
            n++;
        }

        return n > 0 && n + 2 < t.Length && t[n] is '.' or ')' && t[n + 1] == ' ' ? (t[..n] + ".", t[(n + 2)..].Trim()) : null;
    }

    private static bool IsRule(string line)
    {
        var t = line.Trim();
        return t.Length > 2 && t[0] == '|' && t.Contains('-', StringComparison.Ordinal) && t.All(c => c is '|' or '-' or ':' or ' ');
    }

    private static List<string> Cells(string row)
    {
        var cells = new List<string>();
        var b = new StringBuilder();
        for (var i = 1; i < row.Length; i++)
        {
            if (row[i] == '\\' && i + 1 < row.Length && row[i + 1] == '|')
            {
                b.Append('|');
                i++;
            }
            else if (row[i] == '|')
            {
                cells.Add(b.ToString().Trim());
                b.Clear();
            }
            else
            {
                b.Append(row[i]);
            }
        }

        if (b.ToString().Trim() is { Length: > 0 } last)
        {
            cells.Add(last);
        }

        return cells;
    }

    internal static List<MdInline> Inlines(string text)
    {
        var into = new List<MdInline>();
        Inlines(text, new MdInline(string.Empty), into, 0);
        return into;
    }

    private static void Inlines(string s, MdInline style, List<MdInline> into, int depth)
    {
        var b = new StringBuilder();
        void Flush()
        {
            if (b.Length > 0)
            {
                into.Add(style with { Text = b.ToString() });
                b.Clear();
            }
        }

        for (var i = 0; i < s.Length;)
        {
            var c = s[i];
            if (c == '\\' && i + 1 < s.Length && (char.IsPunctuation(s[i + 1]) || char.IsSymbol(s[i + 1])))
            {
                b.Append(s[i + 1]);
                i += 2;
            }
            else if (c == '&' && Entity(s, i) is var (decoded, length))
            {
                b.Append(decoded);
                i += length;
            }
            else if (c == '<' && Break(s, i) is > 0 and var br)
            {
                b.Append('\n');
                i += br;
            }
            else if (c == '`' && Code(s, i) is var (code, codeLength))
            {
                Flush();
                into.Add(style with { Text = code, Code = true });
                i += codeLength;
            }
            else if ((c == '[' || (c == '!' && i + 1 < s.Length && s[i + 1] == '[')) && Link(s, i) is var (label, link, linkLength))
            {
                Flush();
                into.Add(style with { Text = label.Length > 0 ? label : Shown(link), Link = link, IsPicture = c == '!' });
                i += linkLength;
            }
            else if (c is '*' or '_' && depth < MaxDepth && Emphasis(s, i) is var (inner, bold, emphasisLength))
            {
                Flush();
                Inlines(inner, bold ? style with { Bold = true } : style with { Italic = true }, into, depth + 1);
                i += emphasisLength;
            }
            else if (c is 'h' or '<' && Bare(s, i) is var (uri, bareLength))
            {
                Flush();
                into.Add(style with { Text = Shown(uri), Link = uri });
                i += bareLength;
            }
            else
            {
                b.Append(c);
                i++;
            }
        }

        Flush();
    }

    /// <summary>An address as it is shown: with the real name of the host, also where letters of another script imitate it.</summary>
    public static string Shown(Uri link)
    {
        var text = link.Scheme + "://" + link.IdnHost + (link.IsDefaultPort ? string.Empty : ":" + link.Port) + link.PathAndQuery + link.Fragment;
        return text.Length > 200 ? text[..200] + "..." : text;
    }

    /// <summary>A web address without a user name in it (which would hide the host); null for anything else.</summary>
    private static Uri? Web(string address) =>
        address.Length <= 2000 && Uri.TryCreate(address, UriKind.Absolute, out var uri)
        && (uri.Scheme == Uri.UriSchemeHttps || uri.Scheme == Uri.UriSchemeHttp) && uri.UserInfo.Length == 0 && uri.Host.Length > 0 ? uri : null;

    private static (string Text, int Length)? Entity(string s, int i)
    {
        var end = s.IndexOf(';', i, Math.Min(12, s.Length - i));
        if (end < 0)
        {
            return null;
        }

        var raw = s.Substring(i, end - i + 1);
        var text = Clean(WebUtility.HtmlDecode(raw));
        return text == raw ? null : (text, raw.Length);
    }

    private static int Break(string s, int i)
    {
        foreach (var tag in (string[])["<br>", "<br/>", "<br />"])
        {
            if (string.Compare(s, i, tag, 0, tag.Length, StringComparison.OrdinalIgnoreCase) == 0)
            {
                return tag.Length;
            }
        }

        return 0;
    }

    private static (string Code, int Length)? Code(string s, int i)
    {
        var n = 0;
        while (i + n < s.Length && s[i + n] == '`')
        {
            n++;
        }

        if (n > 10)
        {
            return null;
        }

        var end = Find(s, new string('`', n), i + n, 2000);
        return end < 0 ? null : (s[(i + n)..end].Trim(), end + n - i);
    }

    private static (string Text, Uri Link, int Length)? Link(string s, int i)
    {
        var start = s[i] == '!' ? i + 2 : i + 1;
        var close = Find(s, "](", start, 500);
        if (close < 0)
        {
            return null;
        }

        var end = Find(s, ")", close + 2, 2000);
        if (end < 0 || Web(s[(close + 2)..end].Split(' ')[0].Trim('<', '>')) is not { } link)
        {
            return null;
        }

        return (Clean(WebUtility.HtmlDecode(s[start..close])).Replace("\\", string.Empty, StringComparison.Ordinal), link, end + 1 - i);
    }

    private static (string Inner, bool Bold, int Length)? Emphasis(string s, int i)
    {
        var bold = i + 1 < s.Length && s[i + 1] == s[i];
        var mark = new string(s[i], bold ? 2 : 1);
        var start = i + mark.Length;
        if (start >= s.Length || char.IsWhiteSpace(s[start]) || s[start] == s[i] || (s[i] == '_' && i > 0 && char.IsLetterOrDigit(s[i - 1])))
        {
            return null;
        }

        var end = Find(s, mark, start + 1, 2000);
        return end < 0 || char.IsWhiteSpace(s[end - 1]) || (s[i] == '_' && end + mark.Length < s.Length && char.IsLetterOrDigit(s[end + mark.Length]))
            ? null
            : (s[start..end], bold, end + mark.Length - i);
    }

    private static (Uri Link, int Length)? Bare(string s, int i)
    {
        var bracket = s[i] == '<' ? 1 : 0;
        if (string.CompareOrdinal(s, i + bracket, "https://", 0, 8) != 0 && string.CompareOrdinal(s, i + bracket, "http://", 0, 7) != 0)
        {
            return null;
        }

        var end = i + bracket;
        while (end < s.Length && end - i < 2000 && !char.IsWhiteSpace(s[end]) && s[end] is not ('<' or '>' or '"' or '`'))
        {
            end++;
        }

        if (bracket == 0)
        {
            while (s[end - 1] is '.' or ',' or ')' or ';' or ':' or '!' or '?' or '\'' or '*' or '_')
            {
                end--;
            }
        }

        return Web(s[(i + bracket)..end]) is { } link ? (link, end - i + (bracket == 1 && end < s.Length && s[end] == '>' ? 1 : 0)) : null;
    }

    /// <summary>Looks only so far ahead, which keeps the work in proportion to the text.</summary>
    private static int Find(string s, string what, int from, int far) =>
        from >= s.Length ? -1 : s.IndexOf(what, from, Math.Min(far, s.Length - from), StringComparison.Ordinal);
}
