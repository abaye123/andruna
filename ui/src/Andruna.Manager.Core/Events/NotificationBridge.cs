using System.Globalization;
using System.Security.Cryptography;
using System.Text;
using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Sysd;

namespace Andruna.Manager.Core.Events;

/// <summary>
/// A Windows app notification for an Android notification. Windows limits
/// tag and group to 64 characters, so they are derived from the Android
/// identity (package, id, tag) and hashed when longer.
/// </summary>
/// <remarks><paramref name="Icon"/> is the app's small icon (shown as the
/// logo), <paramref name="Silent"/> a notification of a low-importance
/// channel (no sound, as Android plays none).</remarks>
public sealed record ToastRequest(string Tag, string Group, string Title, string Text, string Attribution, string Arguments,
    PngImage? Icon = null, bool Silent = false);

/// <summary>Shows and removes Windows app notifications (the Windows App SDK in the app, a recorder in tests).</summary>
public interface IToastPresenter
{
    void Show(ToastRequest toast);

    void Remove(string tag, string group);
}

/// <summary>
/// An app process that ended abnormally, explained for the user (P-23); with
/// <paramref name="Closed"/>, one that ended itself at once, which is not
/// called a crash (ADR 0190). <paramref name="Details"/> is for a report.
/// </summary>
public sealed record CrashReport(
    string Package, string Label, uint Pid, uint ExitCode, string Reason, DateTimeOffset Time, string Title, string Explanation, bool Closed = false, string Details = "");

/// <summary>Shows the crash dialog.</summary>
public interface ICrashPresenter
{
    void ShowCrash(CrashReport report);
}

/// <summary>
/// The bridge from sysd events to Windows: notifications become app
/// notifications whose click opens the app through andruna-launch. The
/// crash dialog comes from sysd's dialog queue (DialogPump); only for a
/// sysd without it (<see cref="CrashesFromEvents"/>) does an AppCrashed
/// event open it.
/// </summary>
public sealed class NotificationBridge(IToastPresenter toasts, ICrashPresenter crashes, Func<string, string?> labelOf, IStrings strings) : IEventSink
{
    /// <summary>Most toasts shown per app and minute; Android apps can post far more than Windows should show.</summary>
    public const int MaxToastsPerMinute = 20;

    private readonly Dictionary<string, Queue<DateTime>> _recent = new(StringComparer.Ordinal);

    /// <summary>Notifications not shown because an app posted too many.</summary>
    public int Throttled { get; private set; }

    /// <summary>
    /// Show the crash dialog for AppCrashed events: set when sysd does not
    /// know the dialog queue (WaitDialog answered UnknownRequest).
    /// </summary>
    public bool CrashesFromEvents { get; set; }

    public void OnEvent(SysdEvent e)
    {
        switch (e)
        {
            case SysdEvent.NotificationPosted n:
                if (!Allow(n.Package))
                {
                    Throttled++;
                    return;
                }

                // IMPORTANCE_NONE: the channel is blocked; Android shows nothing.
                if (n.Importance == 0)
                {
                    return;
                }

                var label = labelOf(n.Package) ?? n.Package;
                toasts.Show(new ToastRequest(
                    TagFor(n.Id, n.Tag),
                    GroupFor(n.Package),
                    string.IsNullOrWhiteSpace(n.Title) ? label : n.Title,
                    n.Text,
                    label,
                    ClickArguments(n.Package, n.Id, n.Tag),
                    n.Icon,
                    Silent: n.Importance <= LowImportance));
                break;
            case SysdEvent.NotificationRemoved r:
                toasts.Remove(TagFor(r.Id, r.Tag), GroupFor(r.Package));
                break;
            case SysdEvent.AppCrashed c when CrashesFromEvents:
                crashes.ShowCrash(Explain(c, labelOf(c.Package) ?? c.Package, strings));
                break;
            case SysdEvent.MicrophoneInUse m:
                // A silent notification while the app records, removed when
                // it stops (ADR 0176); it opens the app.
                if (m.Active)
                {
                    var appLabel = labelOf(m.Package) ?? m.Package;
                    toasts.Show(new ToastRequest(
                        MicrophoneTag,
                        GroupFor(m.Package),
                        strings.Format("MicrophoneInUseTitle", appLabel),
                        strings.Get("MicrophoneInUseText"),
                        appLabel,
                        OpenArguments(m.Package),
                        Silent: true));
                }
                else
                {
                    toasts.Remove(MicrophoneTag, GroupFor(m.Package));
                }

                break;
        }
    }

    /// <summary>The tag of an app's microphone notification (never an Android notification's: those are "id:tag").</summary>
    public const string MicrophoneTag = "andruna:microphone";

    /// <summary>IMPORTANCE_LOW: shown without sound.</summary>
    public const byte LowImportance = 2;

    /// <summary>The arguments of a click that opens the app.</summary>
    public static string OpenArguments(string package) => $"action=open;package={package}";

    /// <summary>
    /// The arguments of a click on an Android notification: the notification
    /// itself, whose content intent the system server sends (ADR 0187). A
    /// toast's arguments are limited, so one with a very long tag only opens
    /// its app.
    /// </summary>
    public static string ClickArguments(string package, int id, string tag)
    {
        var hex = Convert.ToHexStringLower(Encoding.UTF8.GetBytes(tag));
        var notification = string.Create(CultureInfo.InvariantCulture, $"{OpenArguments(package)};id={id}");
        return hex.Length switch
        {
            0 => notification,
            <= MaxTagHex => $"{notification};tag={hex}",
            _ => OpenArguments(package),
        };
    }

    private const int MaxTagHex = 2048;

    /// <summary>
    /// The package a click asks to open, or null; with the notification
    /// that was clicked as andruna-launch takes it (its id, and its tag in
    /// hex after a colon), null when the click only opens the app.
    /// </summary>
    public static (string Package, string? Notification)? TargetToOpen(string arguments)
    {
        var package = PackageToOpen(arguments);
        if (package is null)
        {
            return null;
        }

        var values = Arguments(arguments);
        var tag = values.GetValueOrDefault("tag", string.Empty);
        return int.TryParse(values.GetValueOrDefault("id"), NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out var id)
            && tag.Length % 2 == 0 && tag.All(char.IsAsciiHexDigit)
            ? (package, string.Create(CultureInfo.InvariantCulture, $"{id}{(tag.Length > 0 ? ":" : string.Empty)}{tag}"))
            : (package, null);
    }

    private static Dictionary<string, string> Arguments(string arguments) =>
        arguments.Split(';', StringSplitOptions.RemoveEmptyEntries)
            .Select(p => p.Split('=', 2))
            .Where(p => p.Length == 2)
            .GroupBy(p => p[0], StringComparer.Ordinal)
            .ToDictionary(g => g.Key, g => g.First()[1], StringComparer.Ordinal);

    /// <summary>The package a notification click asks to open, or null for other arguments.</summary>
    public static string? PackageToOpen(string arguments)
    {
        var parts = arguments.Split(';', StringSplitOptions.RemoveEmptyEntries)
            .Select(p => p.Split('=', 2))
            .Where(p => p.Length == 2)
            .ToDictionary(p => p[0], p => p[1], StringComparer.Ordinal);
        return parts.GetValueOrDefault("action") == "open" && parts.TryGetValue("package", out var package) && PackageNames.IsValid(package)
            ? package
            : null;
    }

    public static string TagFor(int id, string tag) => Fit($"{id}:{tag}");

    public static string GroupFor(string package) => Fit(package);

    /// <summary>The user-facing explanation of a crash.</summary>
    public static CrashReport Explain(SysdEvent.AppCrashed c, string label, IStrings strings) => Explain(
        c.Package, label, c.Pid, c.ExitCode, c.Reason,
        DateTimeOffset.FromUnixTimeMilliseconds((long)Math.Min(c.TimeMs, (ulong)long.MaxValue)), strings);

    /// <summary>The user-facing explanation of a crash.</summary>
    public static CrashReport Explain(string package, string label, uint pid, uint exitCode, string rawReason, DateTimeOffset time, IStrings strings, bool closed = false, string details = "")
    {
        var reason = rawReason.Trim();
        var explanation = closed
            ? strings.Get("ClosedExplanation")
            : !string.IsNullOrEmpty(reason)
            ? strings.Format("CrashReasonApp", reason)
            : exitCode switch
            {
                0xC0000005 => strings.Get("CrashReasonAccessViolation"),
                0xC00000FD => strings.Get("CrashReasonStackOverflow"),
                0xC0000409 => strings.Get("CrashReasonFastFail"),
                0xC0000374 => strings.Get("CrashReasonHeapCorruption"),
                0xC0000017 or 0xC000012D => strings.Get("CrashReasonOutOfMemory"),
                _ => strings.Format("CrashReasonExitCode", $"0x{exitCode:X8}"),
            };
        return new CrashReport(
            package,
            label,
            pid,
            exitCode,
            reason,
            time,
            strings.Format(closed ? "ClosedTitle" : "CrashTitle", label),
            explanation,
            closed,
            details);
    }

    private bool Allow(string package)
    {
        var now = DateTime.UtcNow;
        if (!_recent.TryGetValue(package, out var times))
        {
            times = new Queue<DateTime>();
            _recent[package] = times;
        }

        while (times.Count > 0 && now - times.Peek() > TimeSpan.FromMinutes(1))
        {
            times.Dequeue();
        }

        if (times.Count >= MaxToastsPerMinute)
        {
            return false;
        }

        times.Enqueue(now);
        return true;
    }

    private static string Fit(string value)
    {
        if (value.Length <= 64)
        {
            return value;
        }

        var hash = Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(value)));
        return value[..24] + "~" + hash[..32];
    }
}

/// <summary>Android package names (the rule of crates/andruna-ipc is_valid_package_name).</summary>
public static class PackageNames
{
    public static bool IsValid(string name)
    {
        if (name.Length is 0 or > 255)
        {
            return false;
        }

        var segments = name.Split('.');
        return segments.Length >= 2 && segments.All(s =>
            s.Length > 0 && char.IsAsciiLetter(s[0]) && s.All(c => char.IsAsciiLetterOrDigit(c) || c == '_'));
    }
}
