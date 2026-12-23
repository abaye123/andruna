using Andruna.Manager.Core.Dialogs;
using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Sysd;

namespace Andruna.Manager.Core.ViewModels;

/// <summary>One requested Android permission, with a plain-language description when one is known.</summary>
public sealed record PermissionItem(string Name, string Description, bool IsSensitive);

/// <summary>
/// A permission the user turns on and off on the app's page: its name
/// towards sysd (a permission group or a special app access), what it
/// allows, and a note ("Only this time", off in Windows) or an empty string.
/// </summary>
public sealed record PermissionToggle(string Name, string Description, string Note, bool IsOn);

public static class Permissions
{
    /// <summary>
    /// Permissions with a description in the resources (key <c>Perm_&lt;NAME&gt;</c>), and
    /// whether Android treats them as dangerous (runtime) permissions.
    /// </summary>
    public static readonly IReadOnlyDictionary<string, bool> Known = new Dictionary<string, bool>(StringComparer.Ordinal)
    {
        ["INTERNET"] = false,
        ["ACCESS_NETWORK_STATE"] = false,
        ["POST_NOTIFICATIONS"] = true,
        ["CAMERA"] = true,
        ["RECORD_AUDIO"] = true,
        ["ACCESS_FINE_LOCATION"] = true,
        ["ACCESS_COARSE_LOCATION"] = true,
        ["ACCESS_BACKGROUND_LOCATION"] = true,
        ["READ_CONTACTS"] = true,
        ["WRITE_CONTACTS"] = true,
        ["READ_EXTERNAL_STORAGE"] = true,
        ["WRITE_EXTERNAL_STORAGE"] = true,
        ["READ_MEDIA_IMAGES"] = true,
        ["READ_MEDIA_VIDEO"] = true,
        ["BLUETOOTH_CONNECT"] = true,
        ["ACCESS_LOCAL_NETWORK"] = true,
        ["READ_PHONE_STATE"] = true,
        ["VIBRATE"] = false,
        ["WAKE_LOCK"] = false,
        ["RECEIVE_BOOT_COMPLETED"] = false,
        ["FOREGROUND_SERVICE"] = false,
        ["SCHEDULE_EXACT_ALARM"] = false,
        ["USE_EXACT_ALARM"] = false,
        ["MANAGE_EXTERNAL_STORAGE"] = true,
        ["ACCESS_MEDIA_LOCATION"] = true,
        ["READ_CALENDAR"] = true,
        ["WRITE_CALENDAR"] = true,
        ["WRITE_SETTINGS"] = false,
        ["SYSTEM_ALERT_WINDOW"] = false,
        ["REQUEST_INSTALL_PACKAGES"] = false,
        ["USE_FULL_SCREEN_INTENT"] = false,
        ["QUERY_ALL_PACKAGES"] = false,
        ["INSTALL_SHORTCUT"] = false,
    };

    private const string AndroidPrefix = "android.permission.";

    /// <summary>The groups the user decides about: the description's key, and the permissions in it.</summary>
    private static readonly IReadOnlyDictionary<string, (string Key, string[] Members)> Groups = new Dictionary<string, (string, string[])>(StringComparer.Ordinal)
    {
        ["android.permission-group.MICROPHONE"] = ("Perm_RECORD_AUDIO", ["RECORD_AUDIO"]),
        ["android.permission-group.CAMERA"] = ("Perm_CAMERA", ["CAMERA"]),
        ["android.permission-group.NEARBY_DEVICES"] = ("Perm_BLUETOOTH_CONNECT", ["BLUETOOTH_SCAN", "BLUETOOTH_CONNECT", "BLUETOOTH_ADVERTISE", "NEARBY_WIFI_DEVICES", "UWB_RANGING", "RANGING"]),
        ["android.permission-group.LOCAL_NETWORK"] = ("Perm_ACCESS_LOCAL_NETWORK", ["ACCESS_LOCAL_NETWORK"]),
        ["android.permission-group.LOCATION"] = ("PermGroupLocation", ["ACCESS_FINE_LOCATION", "ACCESS_COARSE_LOCATION"]),
        ["android.permission-group.BACKGROUND_LOCATION"] = ("Perm_ACCESS_BACKGROUND_LOCATION", ["ACCESS_BACKGROUND_LOCATION"]),
        ["android.permission-group.CONTACTS"] = ("PermGroupContacts", ["READ_CONTACTS", "WRITE_CONTACTS", "GET_ACCOUNTS"]),
        ["android.permission-group.NOTIFICATIONS"] = ("Perm_POST_NOTIFICATIONS", ["POST_NOTIFICATIONS"]),
        ["android.permission-group.CALENDAR"] = ("PermGroupCalendar", ["READ_CALENDAR", "WRITE_CALENDAR"]),
        ["android.permission-group.STORAGE"] = ("PermGroupStorage", ["READ_EXTERNAL_STORAGE", "WRITE_EXTERNAL_STORAGE"]),
        ["android.permission-group.READ_MEDIA_VISUAL"] = ("PermGroupPhotos", ["READ_MEDIA_IMAGES", "READ_MEDIA_VIDEO", "READ_MEDIA_VISUAL_USER_SELECTED", "ACCESS_MEDIA_LOCATION"]),
        ["android.permission-group.READ_MEDIA_AURAL"] = ("PermGroupMusic", ["READ_MEDIA_AUDIO"]),
        ["android.permission-group.PHONE"] = ("PermGroupPhone", ["READ_PHONE_STATE", "READ_PHONE_NUMBERS", "CALL_PHONE", "ANSWER_PHONE_CALLS", "ACCEPT_HANDOVER", "USE_SIP"]),
        ["android.permission-group.CALL_LOG"] = ("PermGroupCallLog", ["READ_CALL_LOG", "WRITE_CALL_LOG", "PROCESS_OUTGOING_CALLS"]),
        ["android.permission-group.SMS"] = ("PermGroupSms", ["SEND_SMS", "RECEIVE_SMS", "READ_SMS", "RECEIVE_MMS", "RECEIVE_WAP_PUSH", "READ_CELL_BROADCASTS"]),
        ["android.permission-group.SENSORS"] = ("PermGroupSensors", ["BODY_SENSORS", "BODY_SENSORS_BACKGROUND"]),
        ["android.permission-group.ACTIVITY_RECOGNITION"] = ("PermGroupActivity", ["ACTIVITY_RECOGNITION"]),
    };

    /// <summary>Whether the name is one of Android's permissions or groups; an app may declare others under <c>android.</c>.</summary>
    internal static bool IsAndroid(string name) =>
        name.StartsWith(AndroidPrefix, StringComparison.Ordinal) || name.StartsWith("android.permission-group.", StringComparison.Ordinal);

    /// <summary>Whether a setting is a special access this version has a text for, not a permission group.</summary>
    internal static bool IsSpecialAccess(string name) =>
        name.StartsWith(AndroidPrefix, StringComparison.Ordinal) && Known.ContainsKey(name[AndroidPrefix.Length..]);

    internal static string SpecialAccessTitle(string name, IStrings strings) => strings.Get("Perm_" + name[AndroidPrefix.Length..]);

    /// <summary>
    /// sysd's permission settings of an app as the user reads them. A permission another app declares (ADR 0196)
    /// is shown by its name; one of Android's this version has no text for is left out.
    /// </summary>
    public static IReadOnlyList<PermissionToggle> Toggles(IEnumerable<PermissionSetting> settings, IStrings strings) => settings
        .Select(s => (Setting: s, Key: Groups.TryGetValue(s.Name, out var g) ? g.Key : KeyOf(s.Name) is { } k && Known.ContainsKey(k) ? "Perm_" + k : null))
        .Where(x => x.Key is not null || !IsAndroid(x.Setting.Name))
        .Select(x => new PermissionToggle(
            x.Setting.Name,
            x.Key is null ? strings.Format("PermDeclared", PermissionPrompt.Isolate(x.Setting.Name)) : strings.Get(x.Key),
            x.Setting.State switch
            {
                PermissionState.Once => strings.Get("PermissionOnlyThisTime"),
                PermissionState.OnButOffInWindows => strings.Get("PermissionOffInWindows"),
                _ => string.Empty,
            },
            x.Setting.State != PermissionState.Off))
        .ToList();

    /// <summary>Whether one of <paramref name="toggles"/> decides about the permission.</summary>
    public static bool IsToggled(string permission, IReadOnlyList<PermissionToggle> toggles) => toggles.Any(t =>
        t.Name == permission || (Groups.TryGetValue(t.Name, out var g) && g.Members.Any(m => AndroidPrefix + m == permission)));

    /// <summary>Permissions outside <c>android.permission.</c> with a description.</summary>
    private static readonly IReadOnlyDictionary<string, string> Other = new Dictionary<string, string>(StringComparer.Ordinal)
    {
        ["com.android.launcher.permission.INSTALL_SHORTCUT"] = "INSTALL_SHORTCUT",
    };

    /// <summary>
    /// The suffix of the permission AndroidX declares in every app for its
    /// own non-exported receivers. Only the app itself holds it; Android
    /// does not show it to the user.
    /// </summary>
    private const string OwnReceiverSuffix = ".DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION";

    /// <summary>The description key of a permission, or null.</summary>
    private static string? KeyOf(string name)
    {
        if (Other.TryGetValue(name, out var other))
        {
            return other;
        }

        if (!name.StartsWith(AndroidPrefix, StringComparison.Ordinal))
        {
            return null;
        }

        var shortName = name[AndroidPrefix.Length..];
        // FOREGROUND_SERVICE_<TYPE> (Android 14): a foreground service of one type.
        return shortName.StartsWith("FOREGROUND_SERVICE_", StringComparison.Ordinal) ? "FOREGROUND_SERVICE" : shortName;
    }

    /// <summary>
    /// The permissions as the user reads them: sensitive ones first, then known ones, then the rest by name.
    /// Permissions an app declares for itself under its own package name (<paramref name="package"/>) and
    /// AndroidX's receiver permission are left out, as Android's installer does.
    /// </summary>
    public static IReadOnlyList<PermissionItem> Describe(IEnumerable<string> names, IStrings strings, string? package = null) => names
        .Distinct(StringComparer.Ordinal)
        .Where(n => !n.EndsWith(OwnReceiverSuffix, StringComparison.Ordinal)
            && (package is null || !n.StartsWith(package + ".", StringComparison.Ordinal)))
        .Select(n => KeyOf(n) is { } key && Known.TryGetValue(key, out var sensitive)
            ? new PermissionItem(n, strings.Get("Perm_" + key), sensitive)
            : new PermissionItem(n, strings.Get("PermOther"), false))
        .OrderByDescending(p => p.IsSensitive)
        .ThenBy(p => p.Description == strings.Get("PermOther"))
        .ThenBy(p => p.Name, StringComparer.Ordinal)
        .ToList();
}
