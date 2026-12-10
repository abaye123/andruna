using System.Globalization;
using System.Text;
using System.Text.Json;
using System.Text.RegularExpressions;

namespace Andruna.Manager.Core.Updates;

/// <summary>An installer of a release: which file it is, exactly.</summary>
public sealed record UpdateAsset(long Id, string Name, string Url, long Size, string Sha256);

/// <summary>A release with an installer for this PC. <paramref name="Notes"/> is plain text.</summary>
public sealed record UpdateRelease(string Version, bool Prerelease, string Notes, UpdateAsset Asset);

/// <summary>Reads the release list and picks the version to offer.</summary>
public static partial class ReleaseList
{
    /// <summary>No installer is larger than this.</summary>
    public const long MaxInstaller = 4L * 1024 * 1024 * 1024;

    /// <summary>
    /// The releases that can be offered: published (no drafts), tagged with a
    /// version, with an installer for <paramref name="architecture"/> whose
    /// size and SHA-256 GitHub states. Null when the text is not a release
    /// list (a filter's page in its place).
    /// </summary>
    public static IReadOnlyList<UpdateRelease>? Parse(string json, string architecture, string downloads)
    {
        try
        {
            using var doc = JsonDocument.Parse(json);
            if (doc.RootElement.ValueKind != JsonValueKind.Array)
            {
                return null;
            }

            var list = new List<UpdateRelease>();
            foreach (var r in doc.RootElement.EnumerateArray())
            {
                if (r.ValueKind != JsonValueKind.Object || Flag(r, "draft") || SemVersion.Parse(Text(r, "tag_name")) is not { } version
                    || !r.TryGetProperty("assets", out var assets) || assets.ValueKind != JsonValueKind.Array)
                {
                    continue;
                }

                var asset = assets.EnumerateArray().Select(a => Asset(a, version, architecture, downloads)).FirstOrDefault(a => a is not null);
                if (asset is not null)
                {
                    list.Add(new UpdateRelease(version.ToString(), Flag(r, "prerelease"), ReleaseNotes.ToPlainText(Text(r, "body")), asset));
                }
            }

            return list;
        }
        catch (JsonException)
        {
            return null;
        }
    }

    /// <summary>
    /// The newest release above <paramref name="current"/>, or null. A stable
    /// version is never offered a pre-release. <paramref name="refused"/> are
    /// the SHA-256 digests of installers that failed verification: the next
    /// older one is offered instead, which is how a PC that missed the
    /// release announcing a new certificate reaches it.
    /// </summary>
    public static UpdateRelease? Choose(IEnumerable<UpdateRelease> releases, SemVersion current, IReadOnlyCollection<string> refused) => releases
        .Select(r => (Release: r, Version: SemVersion.Parse(r.Version)))
        .Where(r => r.Version is not null && r.Version.CompareTo(current) > 0)
        .Where(r => current.IsPrerelease || !(r.Version!.IsPrerelease || r.Release.Prerelease))
        .Where(r => !refused.Contains(r.Release.Asset.Sha256))
        .OrderByDescending(r => r.Version)
        .Select(r => r.Release)
        .FirstOrDefault();

    private static UpdateAsset? Asset(JsonElement a, SemVersion version, string architecture, string downloads)
    {
        if (a.ValueKind != JsonValueKind.Object)
        {
            return null;
        }

        // Andruna-0.1.0-alpha.3-setup-arm64-x64.exe
        var name = Text(a, "name");
        var prefix = $"Andruna-{version}-setup-";
        if (!name.StartsWith(prefix, StringComparison.Ordinal) || !name.EndsWith(".exe", StringComparison.Ordinal)
            || !name[prefix.Length..^4].Split('-').Contains(architecture, StringComparer.OrdinalIgnoreCase))
        {
            return null;
        }

        var url = Text(a, "browser_download_url");
        var digest = Digest().Match(Text(a, "digest"));
        if (!url.StartsWith(downloads, StringComparison.Ordinal) || !digest.Success
            || !a.TryGetProperty("size", out var s) || s.ValueKind != JsonValueKind.Number || !s.TryGetInt64(out var size) || size is <= 0 or > MaxInstaller
            || !a.TryGetProperty("id", out var i) || i.ValueKind != JsonValueKind.Number || !i.TryGetInt64(out var id))
        {
            return null;
        }

        return new UpdateAsset(id, name, url, size, digest.Groups[1].Value.ToLowerInvariant());
    }

    private static string Text(JsonElement e, string name) =>
        e.TryGetProperty(name, out var p) && p.ValueKind == JsonValueKind.String ? p.GetString()! : string.Empty;

    private static bool Flag(JsonElement e, string name) => e.TryGetProperty(name, out var p) && p.ValueKind == JsonValueKind.True;

    [GeneratedRegex(@"\Asha256:([0-9A-Fa-f]{64})\z")]
    private static partial Regex Digest();
}

/// <summary>
/// Release notes for a dialog: remote text, so it becomes plain text of a
/// limited length, without links, markup or characters that change how the
/// text around it reads.
/// </summary>
public static partial class ReleaseNotes
{
    public const int MaxLength = 6000;

    private const int MaxSource = 200_000;

    public static string ToPlainText(string? markdown)
    {
        var text = (markdown ?? string.Empty).Replace("\r", string.Empty, StringComparison.Ordinal);
        if (text.Length > MaxSource)
        {
            text = text[..MaxSource];
        }

        try
        {
            text = WithoutMarkup(text);
        }
        catch (RegexMatchTimeoutException)
        {
            // Text made to be slow to read is not shown.
            return string.Empty;
        }

        var b = new StringBuilder(text.Length);
        foreach (var c in text)
        {
            if (c == '\n' || char.GetUnicodeCategory(c) is not (UnicodeCategory.Control or UnicodeCategory.Format or UnicodeCategory.LineSeparator
                or UnicodeCategory.ParagraphSeparator or UnicodeCategory.PrivateUse or UnicodeCategory.OtherNotAssigned))
            {
                b.Append(c);
            }
        }

        text = b.ToString().Trim();
        if (text.Length <= MaxLength)
        {
            return text;
        }

        var cut = text.LastIndexOf('\n', MaxLength);
        return text[..(cut > MaxLength / 2 ? cut : MaxLength)].TrimEnd() + "\n...";
    }

    private static string WithoutMarkup(string text)
    {
        // What is new, without the download instructions before it.
        var start = WhatsNew().Match(text);
        if (start.Success)
        {
            text = text[(start.Index + start.Length)..];
        }

        text = Comment().Replace(text, string.Empty);
        text = Link().Replace(text, "$1");
        text = Address().Replace(text, string.Empty);
        text = Heading().Replace(text, string.Empty);
        text = text.Replace("**", string.Empty, StringComparison.Ordinal).Replace("`", string.Empty, StringComparison.Ordinal);

        // The source wraps its lines; a dialog wraps them itself.
        text = WrappedLine().Replace(text, " ");
        return BlankLines().Replace(text, "\n\n");
    }

    [GeneratedRegex(@"^#{1,6}[ \t]+What's new[^\n]*\n", RegexOptions.Multiline | RegexOptions.IgnoreCase, 1000)]
    private static partial Regex WhatsNew();

    [GeneratedRegex(@"<!--.*?-->", RegexOptions.Singleline, 1000)]
    private static partial Regex Comment();

    [GeneratedRegex(@"!?\[([^\[\]]{0,500})\]\([^()\s]{0,2000}\)", RegexOptions.None, 1000)]
    private static partial Regex Link();

    [GeneratedRegex(@"<?https?://[^\s>)]+>?", RegexOptions.None, 1000)]
    private static partial Regex Address();

    [GeneratedRegex(@"^#{1,6}[ \t]+", RegexOptions.Multiline, 1000)]
    private static partial Regex Heading();

    [GeneratedRegex(@"(?<=\S)\n[ \t]*(?=[^\s\-*|\d])", RegexOptions.None, 1000)]
    private static partial Regex WrappedLine();

    [GeneratedRegex(@"\n[ \t]*\n\s*", RegexOptions.None, 1000)]
    private static partial Regex BlankLines();
}
