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
/// <remarks><paramref name="Icon"/> is drawn from the notification's icons
/// (shown as the logo), <paramref name="Silent"/> a notification of a
/// low-importance channel (no sound, as Android plays none).
/// <paramref name="Quiet"/> goes to the notification center without popping
/// up: an update the app does not want to alert again.</remarks>
public sealed record ToastRequest(string Tag, string Group, string Title, string Text, string Attribution, string Arguments,
    PngImage? Icon = null, bool Silent = false, PictureImage? Picture = null, NotificationProgress? Progress = null, bool Quiet = false)
{
    /// <summary>Its buttons, at most <see cref="NotificationBridge.MaxActions"/>.</summary>
    public ValueList<ToastAction> Actions { get; init; } = ValueList<ToastAction>.Empty;
}

/// <summary>
/// A button of a toast: its title, the arguments of a press, and for one
/// that takes a text the id and the placeholder of its text box.
/// </summary>
public sealed record ToastAction(string Title, string Arguments, string? InputId = null, string Placeholder = "");

/// <summary>
/// A press on a notification's button (ADR 0207): the notification and the
/// action as andruna-launch takes them, and the text the user typed, null
/// for an action that takes none.
/// </summary>
public sealed record NotificationPress(string Package, int Id, string TagHex, string Action, string? Text)
{
    public string Notification => NotificationBridge.Target(Id, TagHex);

    /// <summary>Whether there is something to send: an empty reply is none, as on Android.</summary>
    public bool Complete => Text != string.Empty;
}

/// <summary>Shows and removes Windows app notifications (the Windows App SDK in the app, a recorder in tests).</summary>
public interface IToastPresenter
{
    void Show(ToastRequest toast);

    /// <summary>
    /// Changes the progress and the text of the notification with the same
    /// tag and group in place, whose other parts are the same.
    /// </summary>
    void UpdateProgress(ToastRequest toast);

    void Remove(string tag, string group);
}

/// <summary>
/// An app process that ended abnormally, explained for the user (P-23); with
/// <paramref name="Closed"/>, one that ended itself at once or was not
/// started, which is not called a crash (ADR 0190). <paramref name="Details"/> is for a report.
/// </summary>
public sealed record CrashReport(
    string Package, string Label, uint Pid, uint ExitCode, string Reason, DateTimeOffset Time, string Title, string Explanation, bool Closed = false, string Details = "")
{
    /// <summary>What the user can do about it when Andruna knows (<see cref="ViewModels.GoogleServicesHint"/>), or null.</summary>
    public string? GoogleHint { get; init; }
}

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

    /// <summary>Most updates per app and minute that do not pop up.</summary>
    public const int MaxQuietPerMinute = 120;

    /// <summary>Notifications remembered to tell an update from a new one.</summary>
    private const int MaxRemembered = 64;

    private readonly Dictionary<string, Queue<DateTime>> _recent = new(StringComparer.Ordinal);
    private readonly Dictionary<string, Queue<DateTime>> _recentQuiet = new(StringComparer.Ordinal);
    private readonly Dictionary<(string Tag, string Group), ToastRequest> _shown = [];
    private readonly Queue<(string Tag, string Group)> _shownOrder = new();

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
                // IMPORTANCE_NONE: the channel is blocked; Android shows nothing.
                if (n.Importance == 0)
                {
                    return;
                }

                lock (_shown)
                {
                    Post(n, Request(n, labelOf(n.Package) ?? n.Package));
                }

                break;
            case SysdEvent.NotificationRemoved r:
                lock (_shown)
                {
                    _shown.Remove((TagFor(r.Id, r.Tag), GroupFor(r.Package)));
                    toasts.Remove(TagFor(r.Id, r.Tag), GroupFor(r.Package));
                }

                break;
            case SysdEvent.AppCrashed c when CrashesFromEvents:
                crashes.ShowCrash(Explain(c, labelOf(c.Package) ?? c.Package, strings));
                break;
            case SysdEvent.MicrophoneBlocked b:
                // Stays until the user reads it (ADR 0254).
                var blocked = labelOf(b.Package) ?? b.Package;
                toasts.Show(new ToastRequest(
                    MicrophoneBlockedTag,
                    GroupFor(b.Package),
                    strings.Format("MicrophoneBlockedTitle", blocked),
                    strings.Get("MicrophoneBlockedText"),
                    blocked,
                    OpenArguments(b.Package)));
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

    /// <summary>
    /// The toast of a notification. All text in it is the app's: it is
    /// cleaned and cut so that Windows takes the toast, the buttons' part
    /// first, and a button that would leave too little for the text is left
    /// out.
    /// </summary>
    private static ToastRequest Request(SysdEvent.NotificationPosted n, string label)
    {
        var attribution = ToastText.Line(string.IsNullOrWhiteSpace(n.SubText) ? label : $"{label} \u00B7 {n.SubText}", 200);
        var arguments = ClickArguments(n.Package, n.Id, n.Tag);
        var left = ToastText.Budget - ToastText.Cost(attribution) - ToastText.Cost(arguments);
        var actions = new List<ToastAction>();
        foreach (var a in n.Actions.Take(MaxActions))
        {
            if (PressArguments(n.Package, n.Id, n.Tag, a) is not { } press)
            {
                break;
            }

            var title = ToastText.Line(a.Title, MaxActionText);
            var action = a.Reply is null
                ? new ToastAction(title, press)
                : new ToastAction(title, press, InputOf(a.Index), ToastText.Line(string.IsNullOrWhiteSpace(a.Reply) ? a.Title : a.Reply, MaxActionText));
            var cost = ActionMarkup + ToastText.Cost(action.Title) + ToastText.Cost(press) + ToastText.Cost(action.Placeholder);
            if (left - cost < MinText)
            {
                break;
            }

            left -= cost;
            actions.Add(action);
        }

        var heading = ToastText.Clean(string.IsNullOrWhiteSpace(n.Title) ? label : n.Title, MinText / 2);
        return new ToastRequest(
            TagFor(n.Id, n.Tag),
            GroupFor(n.Package),
            heading,
            ToastText.Clean(n.Text, left - ToastText.Cost(heading)),
            attribution,
            arguments,
            n.Icon,
            Silent: n.Importance <= LowImportance,
            n.Picture,
            n.Progress)
        {
            Actions = new([.. actions]),
        };
    }

    /// <summary>Most buttons of a Windows notification.</summary>
    public const int MaxActions = 5;

    /// <summary>Longest title of a button and placeholder of its text box, escaped.</summary>
    private const int MaxActionText = 120;

    /// <summary>What the buttons leave for the title and the text.</summary>
    private const int MinText = 800;

    /// <summary>The markup of a button and its text box, without the app's texts and the arguments.</summary>
    private const int ActionMarkup = 160;

    /// <summary>
    /// Puts the notification of <paramref name="press"/> back, without
    /// popping up: Windows takes a notification away when one of its buttons
    /// is pressed, and Android leaves it until the app changes or cancels it.
    /// Called before the press is sent, so that the app's answer comes later.
    /// </summary>
    public void Restore(NotificationPress press)
    {
        var tag = Encoding.UTF8.GetString(Convert.FromHexString(press.TagHex));
        lock (_shown)
        {
            if (_shown.TryGetValue((TagFor(press.Id, tag), GroupFor(press.Package)), out var toast))
            {
                toasts.Show(toast with { Quiet = true });
            }
        }
    }

    /// <summary>The id of the text box of the action <paramref name="index"/>.</summary>
    private static string InputOf(byte index) => string.Create(CultureInfo.InvariantCulture, $"reply{index}");

    /// <summary>The arguments of a press on a button, or null when the notification's tag is too long for one.</summary>
    public static string? PressArguments(string package, int id, string tag, NotificationAction action)
    {
        var hex = Convert.ToHexStringLower(Encoding.UTF8.GetBytes(tag));
        return hex.Length > MaxTagHex
            ? null
            : string.Create(
                CultureInfo.InvariantCulture,
                $"action=press;package={package};id={id}{(hex.Length > 0 ? ";tag=" : string.Empty)}{hex};index={action.Index};key={action.Key:x8}{(action.Reply is null ? string.Empty : ";text=1")}");
    }

    /// <summary>
    /// The press that a toast's arguments and the text of its boxes say, or
    /// null for other arguments.
    /// </summary>
    public static NotificationPress? PressedAction(string arguments, IReadOnlyDictionary<string, string> input)
    {
        var values = Arguments(arguments);
        if (values.GetValueOrDefault("action") != "press"
            || !values.TryGetValue("package", out var package) || !PackageNames.IsValid(package)
            || NotificationOf(values) is not var (id, tag)
            || !byte.TryParse(values.GetValueOrDefault("index"), NumberStyles.None, CultureInfo.InvariantCulture, out var index)
            || !uint.TryParse(values.GetValueOrDefault("key"), NumberStyles.AllowHexSpecifier, CultureInfo.InvariantCulture, out var key))
        {
            return null;
        }

        return new NotificationPress(
            package,
            id,
            tag,
            string.Create(CultureInfo.InvariantCulture, $"{index}:{key:x8}"),
            values.ContainsKey("text") ? input.GetValueOrDefault(InputOf(index), string.Empty) : null);
    }

    private static (int Id, string TagHex)? NotificationOf(Dictionary<string, string> values)
    {
        var tag = values.GetValueOrDefault("tag", string.Empty);
        return int.TryParse(values.GetValueOrDefault("id"), NumberStyles.AllowLeadingSign, CultureInfo.InvariantCulture, out var id)
            && tag.Length % 2 == 0 && tag.All(char.IsAsciiHexDigit)
            ? (id, tag)
            : null;
    }

    /// <summary>A notification as andruna-launch takes it: its id, and its tag in hex after a colon.</summary>
    public static string Target(int id, string tagHex) =>
        string.Create(CultureInfo.InvariantCulture, $"{id}{(tagHex.Length > 0 ? ":" : string.Empty)}{tagHex}");

    /// <summary>The tag of an app's microphone notification (never an Android notification's: those are "id:tag").</summary>
    public const string MicrophoneTag = "andruna:microphone";

    /// <summary>Tag of the notice that an app was closed for opening the microphone itself.</summary>
    public const string MicrophoneBlockedTag = "andruna:microphone-blocked";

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

        return (package, NotificationOf(Arguments(arguments)) is var (id, tag) ? Target(id, tag) : null);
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

    /// <summary>
    /// The user-facing explanation of a crash, of an app that ended itself
    /// at once (<paramref name="closed"/>), or of one that was not started
    /// (<paramref name="notOpened"/>).
    /// </summary>
    public static CrashReport Explain(string package, string label, uint pid, uint exitCode, string rawReason, DateTimeOffset time, IStrings strings, bool closed = false, string details = "", bool notOpened = false)
    {
        var reason = rawReason.Trim();
        var explanation = notOpened
            ? strings.Get("NotOpenedExplanation")
            : closed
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
            strings.Format(notOpened ? "NotOpenedTitle" : closed ? "ClosedTitle" : "CrashTitle", label),
            explanation,
            closed || notOpened,
            details);
    }

    /// <summary>
    /// Shows a notification, or updates the one that is there: a progress
    /// bar moves in place, and an update the app wants quiet, or of a
    /// channel without sound, does not pop up again.
    /// </summary>
    private void Post(SysdEvent.NotificationPosted n, ToastRequest toast)
    {
        var key = (toast.Tag, toast.Group);
        var update = _shown.TryGetValue(key, out var before);
        if (update && before!.Progress?.Value is not null && toast.Progress?.Value is not null
            && before with { Progress = toast.Progress, Text = toast.Text } == toast)
        {
            _shown[key] = toast;
            toasts.UpdateProgress(toast);
            return;
        }

        var quiet = update && (n.AlertOnce || toast.Silent);
        if (!(quiet ? Allow(_recentQuiet, n.Package, MaxQuietPerMinute) : Allow(_recent, n.Package, MaxToastsPerMinute)))
        {
            Throttled++;
            return;
        }

        if (!update)
        {
            _shownOrder.Enqueue(key);
            while (_shownOrder.Count > MaxRemembered)
            {
                _shown.Remove(_shownOrder.Dequeue());
            }
        }

        _shown[key] = toast;
        toasts.Show(toast with { Quiet = quiet });
    }

    private static bool Allow(Dictionary<string, Queue<DateTime>> recent, string package, int most)
    {
        var now = DateTime.UtcNow;
        if (!recent.TryGetValue(package, out var times))
        {
            times = new Queue<DateTime>();
            recent[package] = times;
        }

        while (times.Count > 0 && now - times.Peek() > TimeSpan.FromMinutes(1))
        {
            times.Dequeue();
        }

        if (times.Count >= most)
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
