using System.Text.Json;
using System.Text.Json.Serialization;
using System.Text.RegularExpressions;
using Andruna.Manager.Core.Updates;

namespace Andruna.Manager.Core.Components;

/// <summary>A text in the languages the manager has.</summary>
public sealed record LocalText(string En, string He)
{
    public string In(string language) => language.StartsWith("he", StringComparison.OrdinalIgnoreCase) ? He : En;
}

/// <summary>A licence that allows giving the contents on, with its text's address.</summary>
public sealed record ComponentLicence(string Id, string Url);

/// <summary>One file of a package, exactly.</summary>
public sealed record ComponentFile(string Name, long Size, string Sha256);

/// <summary>
/// One set-up step, of a closed list. There is one: <c>install</c>, an app
/// from its APK files (a base and its splits), which must have this package
/// name and signing certificate.
/// </summary>
public sealed record ComponentStep(string Step, string Package, string Signer, IReadOnlyList<string> Files)
{
    public const string Install = "install";
}

/// <summary>One package of the catalogue (ADR 0286).</summary>
public sealed record ComponentPackage(
    string Id,
    string Version,
    string MinAndruna,
    LocalText Name,
    LocalText Description,
    IReadOnlyList<ComponentLicence> Licences,
    string Source,
    string File,
    long Size,
    string Sha256,
    IReadOnlyList<ComponentFile> Contents,
    IReadOnlyList<ComponentStep> Steps)
{
    /// <summary>What the contents take on the disk.</summary>
    [JsonIgnore]
    public long UnpackedSize => Contents.Sum(c => c.Size);
}

/// <summary>A package for a newer Andruna: only what is needed to say so was read.</summary>
public sealed record NewerPackage(string Id, LocalText Name, string MinAndruna);

/// <summary>The list as this Andruna can use it.</summary>
/// <param name="Serial">Grows with every list published; an older list is refused.</param>
/// <param name="Packages">What can be installed.</param>
/// <param name="Newer">What needs a newer Andruna.</param>
/// <param name="Refused">Entries that break a rule, with the rule; they are never offered.</param>
public sealed record ComponentCatalogue(long Serial, IReadOnlyList<ComponentPackage> Packages, IReadOnlyList<NewerPackage> Newer, IReadOnlyList<string> Refused)
{
    public const string Format = "andruna-components";
    public const int FormatVersion = 1;

    public const long MaxPackage = 4L * 1024 * 1024 * 1024;
    public const long MaxUnpacked = 8L * 1024 * 1024 * 1024;
    private const int MaxPackages = 200;
    private const int MaxFiles = 64;

    // Everything stated must be there, and nothing unknown: a field this
    // version does not know could be a rule it does not follow.
    private static readonly JsonSerializerOptions Strict = new()
    {
        PropertyNamingPolicy = JsonNamingPolicy.SnakeCaseLower,
        UnmappedMemberHandling = JsonUnmappedMemberHandling.Disallow,
        RespectNullableAnnotations = true,
        RespectRequiredConstructorParameters = true,
        AllowDuplicateProperties = false,
    };

    private static readonly JsonSerializerOptions Head = new(Strict) { UnmappedMemberHandling = JsonUnmappedMemberHandling.Skip };

    private sealed record Root(string Format, int FormatVersion, long Serial, IReadOnlyList<JsonElement> Packages);

    /// <summary>
    /// Reads the content of a signed catalogue. Null when it is not one, or of
    /// another format version. An entry that breaks a rule is left out and
    /// counted; the others stay usable.
    /// </summary>
    public static ComponentCatalogue? Parse(ReadOnlySpan<byte> json, string andruna)
    {
        Root? root;
        try
        {
            root = JsonSerializer.Deserialize<Root>(json, Strict);
        }
        catch (JsonException)
        {
            return null;
        }

        if (root is null || root.Format != Format || root.FormatVersion != FormatVersion || root.Serial <= 0 || root.Packages.Count > MaxPackages
            || SemVersion.Parse(andruna) is not { } running)
        {
            return null;
        }

        var packages = new List<ComponentPackage>();
        var newer = new List<NewerPackage>();
        var refused = new List<string>();
        var ids = new HashSet<string>(StringComparer.Ordinal);
        foreach (var entry in root.Packages)
        {
            try
            {
                var head = entry.Deserialize<NewerPackage>(Head) ?? throw new JsonException("null");
                var problem = ComponentRules.CheckHead(head) ?? (ids.Add(head.Id) ? null : $"{head.Id}: listed twice");
                if (problem is null && SemVersion.Parse(head.MinAndruna)!.CompareTo(running) > 0)
                {
                    newer.Add(head);
                    continue;
                }

                var package = problem is null ? entry.Deserialize<ComponentPackage>(Strict)! : null;
                problem ??= ComponentRules.Check(package!, MaxFiles);
                if (problem is null)
                {
                    packages.Add(package!);
                }
                else
                {
                    refused.Add(problem);
                }
            }
            catch (JsonException e)
            {
                refused.Add(e.Message);
            }
        }

        return new ComponentCatalogue(root.Serial, packages, newer, refused);
    }
}

/// <summary>What a package must keep to. Each check gives the rule that is broken, or null.</summary>
public static partial class ComponentRules
{
    /// <summary>
    /// The certificate of Google Play services and most of Google's apps
    /// (ADR 0179). Google's other certificates are refused by name when the
    /// package is made (installer/components/build_components.py).
    /// </summary>
    private static readonly HashSet<string> GoogleSigners = new(StringComparer.OrdinalIgnoreCase)
    {
        "f0fd6c5b410f25cb25c3b53346c8972fae30f8ee7411df910480ad6b2d60db83",
    };

    /// <summary>
    /// Google's own apps have no licence that lets others give them out, so
    /// they are never in a package: not under Google's or Android's package
    /// names (Play Store, Play services, Speech Services, the Google app),
    /// nor with Google's certificate.
    /// </summary>
    public static bool IsGoogles(string package, string signer) =>
        new[] { "com.google", "com.android" }.Any(n => package.Equals(n, StringComparison.OrdinalIgnoreCase) || package.StartsWith(n + ".", StringComparison.OrdinalIgnoreCase))
        || GoogleSigners.Contains(signer);

    public static string? CheckHead(NewerPackage p) =>
        !Id().IsMatch(p.Id) ? "a package has no usable id"
        : SemVersion.Parse(p.MinAndruna) is null ? $"{p.Id}: min_andruna is no version"
        : !IsText(p.Name, 100) ? $"{p.Id}: name"
        : null;

    public static string? Check(ComponentPackage p, int maxFiles)
    {
        string? Broken(string rule) => $"{p.Id}: {rule}";
        if (SemVersion.Parse(p.Version) is null)
        {
            return Broken("version is no version");
        }

        if (!IsText(p.Description, 1000))
        {
            return Broken("description");
        }

        if (p.Licences.Count is 0 or > 8 || p.Licences.Any(l => l.Id.Length is 0 or > 60 || l.Id.Any(char.IsControl) || !IsHttps(l.Url)))
        {
            return Broken("no licence with an https link");
        }

        if (!IsHttps(p.Source))
        {
            return Broken("no https link to the source");
        }

        if (!IsFileName(p.File) || !p.File.EndsWith(".zip", StringComparison.Ordinal) || p.Size is <= 0 or > ComponentCatalogue.MaxPackage || !Sha256().IsMatch(p.Sha256))
        {
            return Broken("file, size or sha256");
        }

        if (p.Contents.Count == 0 || p.Contents.Count > maxFiles
            || p.Contents.Any(c => !IsFileName(c.Name) || c.Size is <= 0 or > ComponentCatalogue.MaxUnpacked || !Sha256().IsMatch(c.Sha256))
            || p.Contents.DistinctBy(c => c.Name, StringComparer.OrdinalIgnoreCase).Count() != p.Contents.Count
            || p.UnpackedSize > ComponentCatalogue.MaxUnpacked)
        {
            return Broken("contents");
        }

        if (p.Steps.Count == 0)
        {
            return Broken("no steps");
        }

        foreach (var s in p.Steps)
        {
            if (s.Step != ComponentStep.Install)
            {
                return Broken($"unknown step {s.Step}");
            }

            if (IsGoogles(s.Package, s.Signer))
            {
                return Broken($"{s.Package} is Google's");
            }

            if (!Package().IsMatch(s.Package) || !Sha256().IsMatch(s.Signer) || s.Files.Count == 0
                || s.Files.Any(f => !IsApk(f) || p.Contents.All(c => c.Name != f)))
            {
                return Broken("an install step");
            }
        }

        // Each APK is installed by one step, and no app twice.
        var used = p.Steps.SelectMany(s => s.Files).ToList();
        return used.Count != used.Distinct(StringComparer.Ordinal).Count()
            || p.Contents.Any(c => IsApk(c.Name) && !used.Contains(c.Name))
            || p.Steps.DistinctBy(s => s.Package, StringComparer.Ordinal).Count() != p.Steps.Count
            ? Broken("an APK or an app that is not in exactly one step")
            : null;
    }

    private static bool IsApk(string name) => name.EndsWith(".apk", StringComparison.OrdinalIgnoreCase);

    /// <summary>A plain name: no folders, so nothing can be written elsewhere, and none of Windows' device names.</summary>
    public static bool IsFileName(string name) => FileName().IsMatch(name) && !name.EndsWith('.') && !Device().IsMatch(name);

    private static bool IsHttps(string url) => url.Length <= 500 && Uri.TryCreate(url, UriKind.Absolute, out var u) && u.Scheme == Uri.UriSchemeHttps;

    private static bool IsText(LocalText t, int max) =>
        new[] { t.En, t.He }.All(s => !string.IsNullOrWhiteSpace(s) && s.Length <= max && !s.Any(c => char.IsControl(c) && c != '\n'));

    [GeneratedRegex(@"\A[a-z0-9][a-z0-9-]{0,59}\z")]
    private static partial Regex Id();

    [GeneratedRegex(@"\A[0-9a-f]{64}\z")]
    private static partial Regex Sha256();

    [GeneratedRegex(@"\A[A-Za-z][A-Za-z0-9_]*(\.[A-Za-z][A-Za-z0-9_]*)+\z")]
    private static partial Regex Package();

    [GeneratedRegex(@"\A[A-Za-z0-9][A-Za-z0-9._-]{0,99}\z")]
    private static partial Regex FileName();

    [GeneratedRegex(@"\A(con|prn|aux|nul|com[0-9]|lpt[0-9])(\..*)?\z", RegexOptions.IgnoreCase | RegexOptions.CultureInvariant)]
    private static partial Regex Device();
}
