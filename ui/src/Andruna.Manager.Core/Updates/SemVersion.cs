using System.Globalization;
using System.Numerics;
using System.Text.RegularExpressions;

namespace Andruna.Manager.Core.Updates;

/// <summary>
/// A version by the rules of Semantic Versioning 2.0.0, compared by
/// precedence: 0.1.0-alpha.3 &lt; 0.1.0-alpha.10 &lt; 0.1.0. Build metadata
/// is read and ignored.
/// </summary>
public sealed partial class SemVersion : IComparable<SemVersion>, IEquatable<SemVersion>
{
    private readonly BigInteger[] _core;
    private readonly string[] _prerelease;

    private SemVersion(BigInteger[] core, string[] prerelease)
    {
        _core = core;
        _prerelease = prerelease;
    }

    public bool IsPrerelease => _prerelease.Length > 0;

    /// <summary>Reads <c>1.2.3-alpha.4</c>, also with a leading <c>v</c> (a release tag); null when it is no version.</summary>
    public static SemVersion? Parse(string? text)
    {
        if (text is null || text.Length > 128)
        {
            return null;
        }

        var m = Pattern().Match(text);
        if (!m.Success)
        {
            return null;
        }

        var core = new[] { "major", "minor", "patch" }.Select(g => Number(m.Groups[g].Value)).ToArray();
        return new SemVersion(core, m.Groups["pre"].Success ? m.Groups["pre"].Value.Split('.') : []);
    }

    public int CompareTo(SemVersion? other)
    {
        if (other is null)
        {
            return 1;
        }

        for (var i = 0; i < _core.Length; i++)
        {
            var c = _core[i].CompareTo(other._core[i]);
            if (c != 0)
            {
                return c;
            }
        }

        if (!IsPrerelease || !other.IsPrerelease)
        {
            // A release comes after its pre-releases.
            return other.IsPrerelease.CompareTo(IsPrerelease);
        }

        for (var i = 0; i < Math.Min(_prerelease.Length, other._prerelease.Length); i++)
        {
            var c = CompareIdentifiers(_prerelease[i], other._prerelease[i]);
            if (c != 0)
            {
                return c;
            }
        }

        return _prerelease.Length.CompareTo(other._prerelease.Length);
    }

    private static int CompareIdentifiers(string a, string b)
    {
        var numericA = a.All(char.IsAsciiDigit);
        var numericB = b.All(char.IsAsciiDigit);
        if (numericA && numericB)
        {
            return Number(a).CompareTo(Number(b));
        }

        // Numbers come before words.
        return numericA != numericB ? (numericA ? -1 : 1) : Math.Sign(string.CompareOrdinal(a, b));
    }

    private static BigInteger Number(string digits) => BigInteger.Parse(digits, NumberStyles.None, CultureInfo.InvariantCulture);

    public bool Equals(SemVersion? other) => other is not null && CompareTo(other) == 0;

    public override bool Equals(object? obj) => Equals(obj as SemVersion);

    public override int GetHashCode() => ToString().GetHashCode(StringComparison.Ordinal);

    public override string ToString() => string.Join('.', _core) + (IsPrerelease ? "-" + string.Join('.', _prerelease) : string.Empty);

    [GeneratedRegex(@"\Av?(?<major>0|[1-9][0-9]*)\.(?<minor>0|[1-9][0-9]*)\.(?<patch>0|[1-9][0-9]*)(-(?<pre>(0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*)(\.(0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*))*))?(\+[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?\z", RegexOptions.ExplicitCapture)]
    private static partial Regex Pattern();
}
