using System.Text;
using System.Text.RegularExpressions;

namespace Andruna.Manager.Core.Diagnostics;

/// <summary>
/// The personal data of this PC that a problem report must not carry: the
/// user name, the machine name and the user profile's paths.
/// </summary>
public sealed record RedactionContext(string UserName, string MachineName, IReadOnlyList<string> ProfilePaths)
{
    /// <summary>The current user and PC.</summary>
    public static RedactionContext Current()
    {
        var paths = new List<string>();
        foreach (var p in new[]
                 {
                     Environment.GetFolderPath(Environment.SpecialFolder.UserProfile),
                     Environment.GetEnvironmentVariable("USERPROFILE"),
                 })
        {
            if (!string.IsNullOrEmpty(p) && !paths.Contains(p, StringComparer.OrdinalIgnoreCase))
            {
                paths.Add(p);
            }
        }

        return new RedactionContext(Environment.UserName, Environment.MachineName, paths);
    }
}

/// <summary>
/// Removes personal data from report text: paths under the user profile
/// (replaced by <c>%USERPROFILE%</c>), e-mail addresses, Windows account
/// SIDs, IPv4 and IPv6 addresses (not loopback or unspecified ones), MAC
/// addresses, Wi-Fi network names written as <c>ssid=</c>, positions on the
/// map, the user name and the machine name (as whole words), and what signs in: passwords,
/// tokens, cookies and keys an app or microG wrote to its log. Also what
/// Andruna itself wrote to its log of the content of apps in the past.
/// </summary>
public static partial class Redactor
{
    public const string ProfileToken = "%USERPROFILE%";
    public const string UserToken = "<user>";
    public const string MachineToken = "<pc>";
    public const string EmailToken = "<email>";
    public const string SidToken = "<sid>";
    public const string IpToken = "<ip>";
    public const string MacToken = "<mac>";
    public const string SsidToken = "<wifi>";
    public const string PositionToken = "<position>";
    public const string SecretToken = "<secret>";
    public const string ContentToken = "<private>";

    // What Andruna up to 0.1.0-alpha.5 wrote to its log of the content of
    // apps: such logs are still there after an update. What an app plays, its
    // shortcuts and the titles of its windows, in base64 or hex. The lines
    // of today end with "(sizes)" and hold none.
    [GeneratedRegex(@"(@\W?andruna (?:media-session|media-art|shortcuts|task-title) [^\s""]+)(?![^""\r\n]* \((?:sizes?|count)\)) [^""\r\n]+")]
    private static partial Regex OldReply();

    // The title of what plays, the site of a link, the file of a download.
    [GeneratedRegex(@"(event=(?:media_controls_shown|uri_handoff|download_\w+_failed|user_folder_move_failed)\b[^\r\n]*?\s(?:title|host|path)=)(?:""(?:[^""\\\r\n]|\\.)*""|[^\s""]+)")]
    private static partial Regex OldEvent();

    [GeneratedRegex(@"( task description: label=).*?(?= primary color #)")]
    private static partial Regex OldTaskLabel();

    // Tokens known by their own form: JWTs, Google's access, refresh,
    // account, API and FCM registration tokens.
    [GeneratedRegex(@"(?<![\w-])(?:eyJ[\w-]{8,}\.[\w-]{8,}(?:\.[\w-]*)*|ya29\.[\w.-]{16,}|1//0[\w-]{16,}|(?:aas_et|oauth2(?:rt)?_\d+)/[\w./+=-]{8,}|AIza[\w-]{30,}|[\w-]{11,}:APA91b[\w-]{16,})")]
    private static partial Regex KnownToken();

    // An Authorization value: the scheme stays.
    [GeneratedRegex(@"(?i)\b((?:bearer|basic|aidlogin|googlelogin\s+auth=|oauth)\s*)(?<=[\s=])[\w.~+/:=-]{16,}")]
    private static partial Regex Authorization();

    // An Authorization header of a scheme whose value may be short.
    [GeneratedRegex(@"(?i)(authorization\\?[""']?\s*[:=]\s*\\?[""']?(?:basic|bearer|negotiate|ntlm)\s+)[^\s""'\\,;<]+")]
    private static partial Regex AuthorizationHeader();

    // A Cookie or Set-Cookie header, to the end of the quoted text or line.
    [GeneratedRegex(@"(?i)(\b(?:set-)?cookie2?\\?[""']?\s*[:=]\s*\\?[""']?)(?!null\b)(?:=\\?""[^""\\\r\n]*\\?""|[^""'\\\r\n])+")]
    private static partial Regex Cookie();

    // password=..., "access_token":"...", X-Api-Key: ...; also inside a JSON
    // string, where the quotes are escaped.
    [GeneratedRegex(@"(?i)((?<![a-z\d_.-])[a-z\d_.-]{0,64}?(?:password|passwd|pwd|passcode|otp|secret|client_?secret|token|(?:access|refresh|id|auth|session|push|fcm|device|registration|security|csrf|xsrf|integrity|bearer|master)_?token|api_?key|auth_?key|private_?key|session_?id|jsessionid|phpsessid|authorization)\\?[""']?\s*[=:]\s*)(?:\\""(?<v>(?:[^""\\\r\n]|\\\\\\"")*)|""(?<v>(?:[^""\\\r\n]|\\[^\r\n])*)|'(?<v>[^'\r\n]*)|(?<v>(?:[^\s,;&""'<>()\[\]{}\\]|&(?![\w.%-]*=))+))")]
    private static partial Regex NamedSecret();

    // The parameters of a sign-in address.
    [GeneratedRegex(@"(?i)([?&](?:code|sig|signature|key|state|ticket|auth|assertion|nonce)=)[^&\s""'\\<>]{6,}")]
    private static partial Regex UrlSecret();

    [GeneratedRegex(@"(?<![\w+/=.$-])[A-Za-z0-9+/_-]{40,}={0,2}(?![\w.$])")]
    private static partial Regex Blob();

    [GeneratedRegex(@"[A-Za-z0-9._%+\-]+@[A-Za-z0-9\-]+(\.[A-Za-z0-9\-]+)*\.[A-Za-z]{2,}")]
    private static partial Regex Email();

    [GeneratedRegex(@"S-1-5-21(-\d+){1,4}")]
    private static partial Regex Sid();

    private const string Octet = @"(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)";

    [GeneratedRegex(@"(?<![\w.])" + Octet + @"(?:\." + Octet + @"){3}(?![\w]|\.\d)")]
    private static partial Regex Ipv4();

    // Full (8 groups) or compressed (with "::") forms; a lone "::" or
    // C++ / Rust paths ("std::vector") have no hex groups on both sides or
    // contain letters past "f", and are left alone.
    [GeneratedRegex(@"(?<![\w:.])(?:(?:[0-9A-Fa-f]{1,4}:){7}[0-9A-Fa-f]{1,4}|(?:[0-9A-Fa-f]{1,4}(?::[0-9A-Fa-f]{1,4}){0,6})?::(?:[0-9A-Fa-f]{1,4}(?::[0-9A-Fa-f]{1,4}){0,6})?)(?:%[\w]+)?(?![\w:.])")]
    private static partial Regex Ipv6();

    [GeneratedRegex(@"(?<![\w:-])[0-9A-Fa-f]{2}([:-])[0-9A-Fa-f]{2}(?:\1[0-9A-Fa-f]{2}){4}(?![\w:-])")]
    private static partial Regex Mac();

    [GeneratedRegex(@"(?i)(\b(?:b?ssid|wifi_name|wlan_name|network_name)\s*[=:]\s*)(""[^""\n]*""|'[^'\n]*'|[^\s,;]+)")]
    private static partial Regex Ssid();

    // lat=..., "longitude": ..., mLatitude=..., latitudeE7=...
    [GeneratedRegex(@"(?i)((?:(?<![a-z])m?(?:lat|lng|lon)|latitude|longitude)(?:_?e[67])?\\?[""']?(?:\s*[:=]\s*|\s+)\\?[""']?)-?(?:\d{1,3}\.\d+|\d{6,10})(?![\w.])")]
    private static partial Regex NamedCoordinate();

    private const string Latitude = @"[+-]?(?:[0-8]?\d|90)\.";
    private const string Longitude = @"[+-]?(?:1[0-7]\d|180|\d?\d)\.";
    private const string Between = @"(?:\s*[,;/]\s*|%2C|\s+)";

    // Two numbers that a word before them makes a position, as in Android's
    // own "Location[gps 32.08,34.78" and in geo: and map addresses.
    [GeneratedRegex(@"(?i)((?:(?<![a-z])(?:location|position|coordinates?|coords?|latlng|lat/lng|geo|gps|fused|network|passive)|[?&](?:ll|sll|q|center|near|loc|daddr|saddr))(?:[\s:=(\[{""'\\]|%3A){1,4})" + Latitude + @"\d{2,}" + Between + Longitude + @"\d{2,}(?![\w.])")]
    private static partial Regex Position();

    // Two numbers so exact, and in range, that they are a position (four
    // digits are about 10 m). Both below 1 are a scale or a share.
    [GeneratedRegex(@"(?<![\w.+-])(?![+-]?0\.\d+" + Between + @"[+-]?0\.)" + Latitude + @"\d{4,}\s*,\s*" + Longitude + @"\d{4,}(?![\w.])")]
    private static partial Regex ExactPosition();

    [GeneratedRegex("[‎‏⁦-⁩]")]
    private static partial Regex BidiControls();

    public static string Redact(string text, RedactionContext context)
    {
        if (string.IsNullOrEmpty(text))
        {
            return text;
        }

        // Reports are plain text (a .zip, an issue): the bidi controls the UI
        // strings carry (isolates U+2066..U+2069, marks U+200E and U+200F, the
        // non-breaking hyphen of versions) only lay out the window's text.
        text = BidiControls().Replace(text, string.Empty).Replace('‑', '-');

        // Longest first, so a nested profile path is replaced whole.
        foreach (var path in context.ProfilePaths.Where(p => p.Length > 3).OrderByDescending(p => p.Length))
        {
            var trimmed = path.TrimEnd('\\', '/');
            foreach (var form in new[] { trimmed, trimmed.Replace('\\', '/'), trimmed.Replace("\\", "\\\\", StringComparison.Ordinal) })
            {
                text = text.Replace(form, ProfileToken, StringComparison.OrdinalIgnoreCase);
            }
        }

        text = OldReply().Replace(text, m => m.Groups[1].Value + " " + ContentToken);
        text = OldEvent().Replace(text, m => m.Groups[1].Value + ContentToken);
        text = OldTaskLabel().Replace(text, m => m.Groups[1].Value + ContentToken);
        text = KnownToken().Replace(text, SecretToken);
        text = Authorization().Replace(text, m => m.Groups[1].Value + SecretToken);
        text = AuthorizationHeader().Replace(text, m => m.Groups[1].Value + SecretToken);
        text = Cookie().Replace(text, m => m.Groups[1].Value + SecretToken);
        text = NamedSecret().Replace(text, HideNamed);
        text = UrlSecret().Replace(text, m => m.Groups[1].Value + SecretToken);
        text = Blob().Replace(text, m => IsRandom(m.Value) ? SecretToken : m.Value);
        text = NamedCoordinate().Replace(text, m => m.Groups[1].Value + PositionToken);
        text = Position().Replace(text, m => m.Groups[1].Value + PositionToken);
        text = ExactPosition().Replace(text, PositionToken);
        text = Email().Replace(text, EmailToken);
        text = Sid().Replace(text, SidToken);
        text = Ssid().Replace(text, m => m.Groups[1].Value + SsidToken);
        text = Mac().Replace(text, MacToken);
        text = Ipv6().Replace(text, m => IsPrivateIpv6(m.Value) ? IpToken : m.Value);
        text = Ipv4().Replace(text, m => m.Value.StartsWith("127.", StringComparison.Ordinal) || m.Value == "0.0.0.0" ? m.Value : IpToken);
        text = ReplaceWord(text, context.UserName, UserToken);
        text = ReplaceWord(text, context.MachineName, MachineToken);
        return text;
    }

    /// <summary>
    /// Hides the value of a named secret. What says there is none stays (it
    /// is often the reason of a failure), and so do short numbers of a token,
    /// which are counters; a password or a code is hidden whatever it is.
    /// </summary>
    private static string HideNamed(Match m)
    {
        var value = m.Groups["v"];
        var name = m.Groups[1].Value;
        var always = new[] { "password", "passwd", "pwd", "passcode", "otp", "secret" }
            .Any(n => name.Contains(n, StringComparison.OrdinalIgnoreCase));
        if (value.Length == 0
            || value.Value is "null" or "true" or "false" or "none" or "empty" or "Bearer" or "Basic" or "AidLogin" or "GoogleLogin" or "OAuth" or SecretToken
            || (!always && value.Length < 8))
        {
            return m.Value;
        }

        return m.Value[..(value.Index - m.Index)] + SecretToken;
    }

    /// <summary>
    /// Whether a long run of Base64 characters is data and not a name or a
    /// path: upper case, lower case and digits mixed in one part of it.
    /// Hashes and build ids (one case) and mangled symbols stay: a crash
    /// report is read by them.
    /// </summary>
    private static bool IsRandom(string run)
    {
        if (run.StartsWith("_Z", StringComparison.Ordinal) || run.StartsWith("_R", StringComparison.Ordinal)
            || run.StartsWith("Java_", StringComparison.Ordinal))
        {
            return false;
        }

        var part = run.Split('/').MaxBy(p => p.Length)!;
        return part.Length >= 20
            && part.Any(char.IsAsciiLetterUpper)
            && part.Any(char.IsAsciiLetterLower)
            && part.Count(char.IsAsciiDigit) * 16 >= part.Length;
    }

    /// <summary>
    /// Whether an IPv6-looking match is an address worth hiding: at least
    /// two hex groups with a digit among them, and not loopback (<c>::1</c>).
    /// </summary>
    private static bool IsPrivateIpv6(string match)
    {
        var address = match.Split('%')[0];
        if (address is "::1" or "::")
        {
            return false;
        }

        var groups = address.Split(':', StringSplitOptions.RemoveEmptyEntries);
        return groups.Length >= 2 && address.Any(char.IsAsciiDigit);
    }

    /// <summary>
    /// Replaces <paramref name="word"/> where it is not part of a longer word
    /// (letters, digits, <c>_</c>), ignoring case. Names shorter than two
    /// characters are left alone: they would match ordinary text.
    /// </summary>
    private static string ReplaceWord(string text, string word, string token)
    {
        if (string.IsNullOrWhiteSpace(word) || word.Length < 2)
        {
            return text;
        }

        var pattern = @"(?<![\p{L}\p{N}_])" + Regex.Escape(word) + @"(?![\p{L}\p{N}_])";
        return Regex.Replace(text, pattern, token, RegexOptions.IgnoreCase | RegexOptions.CultureInvariant);
    }
}

/// <summary>The project on GitHub.</summary>
public static class ProjectLinks
{
    /// <summary>The project's repository, opened in the browser by "Star us on GitHub".</summary>
    public const string RepositoryUrl = "https://github.com/abaye123/andruna";
}
