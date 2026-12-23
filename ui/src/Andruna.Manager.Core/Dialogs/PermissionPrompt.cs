using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Core.Dialogs;

/// <summary>One answer button of a system dialog.</summary>
public sealed record PromptButton(string Text, ushort Choice);

/// <summary>
/// A runtime permission request as the user reads it (P-22): the app's icon
/// and label, one question for the permission group, and Android's answers:
/// "While using the app", "Only this time" and "Don't allow" for the groups
/// with one-time grants (camera, microphone, location), else "Allow" and
/// "Don't allow". No answer is the default: Enter does not grant.
/// For location, when Windows has no position (or only a rough one, or
/// location is off), <see cref="LocationNote"/> says so and the dialog offers
/// to choose a location by hand (ADR 0136). For contacts, when Windows'
/// privacy settings turn them off, <see cref="WindowsNote"/> says so (ADR 0231).
/// A special app access (all files, ADR 0146; drawing over other apps and
/// changing system settings, ADR 0203; installing other apps, ADR 0211) comes with the permission itself as
/// its group: one question and what the access covers in Andruna. So does a
/// permission another app declares (ADR 0196): the dialog names it.
/// </summary>
public sealed record PermissionPrompt(
    string WindowTitle,
    string Question,
    IReadOnlyList<string> Details,
    string Label,
    string Package,
    string IconPngPath,
    IReadOnlyList<PromptButton> Buttons,
    string LocationNote = "",
    string WindowsNote = "")
{
    /// <summary>Whether the dialog offers to choose a location by hand.</summary>
    public bool OffersManualLocation => LocationNote.Length > 0;

    public bool Equals(PermissionPrompt? other) => other is not null &&
        (WindowTitle, Question, Label, Package, IconPngPath, LocationNote, WindowsNote) ==
        (other.WindowTitle, other.Question, other.Label, other.Package, other.IconPngPath, other.LocationNote, other.WindowsNote) &&
        Details.SequenceEqual(other.Details) && Buttons.SequenceEqual(other.Buttons);

    public override int GetHashCode() => Question.GetHashCode(StringComparison.Ordinal);

    private const string GroupPrefix = "android.permission-group.";

    /// <summary>All files access: sysd asks for it with the permission as the group.</summary>
    public const string AllFilesAccess = "android.permission.MANAGE_EXTERNAL_STORAGE";

    /// <summary>Drawing over other apps.</summary>
    public const string Overlay = "android.permission.SYSTEM_ALERT_WINDOW";

    /// <summary>Changing Android's system settings.</summary>
    public const string WriteSettings = "android.permission.WRITE_SETTINGS";

    /// <summary>Installing other apps ("Install unknown apps", ADR 0211).</summary>
    public const string InstallApps = "android.permission.REQUEST_INSTALL_PACKAGES";

    /// <summary>Opening a window at once for a notification (ADR 0237).</summary>
    public const string FullScreen = "android.permission.USE_FULL_SCREEN_INTENT";

    /// <summary>The prompt for a permission dialog; the label is isolated as its own direction inside the sentence.</summary>
    public static PermissionPrompt For(SysdDialog dialog, IStrings strings)
    {
        var p = (DialogBody.Permission)dialog.Body;
        var label = Isolate(string.IsNullOrWhiteSpace(dialog.Label) ? dialog.Package : dialog.Label);
        var group = p.Group.StartsWith(GroupPrefix, StringComparison.Ordinal) ? p.Group[GroupPrefix.Length..] : p.Group;
        if (IsDeclaredByApp(p))
        {
            // Never read as one of Android's groups, whatever its name.
            group = string.Empty;
        }

        var question = group switch
        {
            "CALENDAR" => strings.Format("PermissionAskCalendar", label),
            "CALL_LOG" => strings.Format("PermissionAskCallLog", label),
            "CAMERA" => strings.Format("PermissionAskCamera", label),
            "CONTACTS" => strings.Format("PermissionAskContacts", label),
            "LOCATION" => strings.Format("PermissionAskLocation", label),
            "BACKGROUND_LOCATION" => strings.Format("PermissionAskBackgroundLocation", label),
            "LOCAL_NETWORK" => strings.Format("PermissionAskLocalNetwork", label),
            "MICROPHONE" => strings.Format("PermissionAskMicrophone", label),
            "NEARBY_DEVICES" => strings.Format("PermissionAskNearbyDevices", label),
            "NOTIFICATIONS" => strings.Format("PermissionAskNotifications", label),
            "PHONE" => strings.Format("PermissionAskPhone", label),
            "READ_MEDIA_AURAL" => strings.Format("PermissionAskMusic", label),
            "READ_MEDIA_VISUAL" => strings.Format("PermissionAskPhotos", label),
            "SENSORS" => strings.Format("PermissionAskSensors", label),
            "ACTIVITY_RECOGNITION" => strings.Format("PermissionAskActivity", label),
            "SMS" => strings.Format("PermissionAskSms", label),
            "STORAGE" => strings.Format("PermissionAskStorage", label),
            AllFilesAccess => strings.Format("PermissionAskAllFiles", label),
            Overlay => strings.Format("PermissionAskOverlay", label),
            WriteSettings => strings.Format("PermissionAskWriteSettings", label),
            InstallApps => strings.Format("PermissionAskInstallApps", label),
            FullScreen => strings.Format("PermissionAskFullScreen", label),
            _ when IsDeclaredByApp(p) => strings.Format("PermissionAskDeclared", label),
            _ => null,
        };

        // A group without its own sentence: the generic question and what each permission does.
        IReadOnlyList<string> details = group switch
        {
            AllFilesAccess => [strings.Format("PermissionAllFilesDetail", label)],
            Overlay => [strings.Format("PermissionOverlayDetail", label)],
            WriteSettings => [strings.Get("PermissionWriteSettingsDetail")],
            InstallApps => [strings.Get("PermissionInstallAppsDetail")],
            FullScreen => [strings.Get("PermissionFullScreenDetail")],
            "BACKGROUND_LOCATION" => [strings.Get("PermissionBackgroundLocationDetail")],
            "LOCAL_NETWORK" => [strings.Get("PermissionLocalNetworkDetail")],
            _ when IsDeclaredByApp(p) => [Isolate(p.Group)],
            _ when question is null => Permissions.Describe(p.Permissions, strings).Select(i => i.Description).Distinct(StringComparer.Ordinal).ToList(),
            _ => [],
        };
        question ??= strings.Format("PermissionAskOther", label);

        IReadOnlyList<PromptButton> buttons = p.OneTime
            ?
            [
                new(strings.Get("PermissionWhileUsing"), DialogChoice.Allow),
                new(strings.Get("PermissionOnlyThisTime"), DialogChoice.AllowOnce),
                new(strings.Get("PermissionDeny"), DialogChoice.Deny),
            ]
            :
            [
                new(strings.Get(group == "BACKGROUND_LOCATION" ? "PermissionAllTheTime" : "PermissionAllow"), DialogChoice.Allow),
                new(strings.Get("PermissionDeny"), DialogChoice.Deny),
            ];

        var note = group == "LOCATION" ? p.WindowsLocation switch
        {
            WindowsLocation.NoPosition => strings.Get("PermissionLocationNoSensor"),
            WindowsLocation.Off => strings.Get("PermissionLocationOff"),
            WindowsLocation.Rough => strings.Get("PermissionLocationRough"),
            _ => string.Empty,
        } : string.Empty;
        var windows = group == "CONTACTS" && p.WindowsLocation == WindowsLocation.Off
            ? strings.Get("PermissionContactsOff")
            : string.Empty;

        return new PermissionPrompt(
            strings.Get("PermissionWindowTitle"),
            question,
            details,
            dialog.Label,
            dialog.Package,
            dialog.IconPngPath,
            buttons,
            note,
            windows);
    }

    /// <summary>Whether sysd asks for one permission that an app, not Android, declares.</summary>
    private static bool IsDeclaredByApp(DialogBody.Permission p) =>
        !Permissions.IsAndroid(p.Group) && p.Permissions.Count == 1 && p.Permissions[0] == p.Group;

    /// <summary>
    /// The camera source question (ADR 0175), shown as a permission request
    /// is: "&lt;App&gt; wants to use the camera." with "Use the camera",
    /// "Choose an image" and "Cancel". Cancel and closing the window are both
    /// <see cref="DialogChoice.Dismissed"/>: the app's camera does not open.
    /// </summary>
    public static PermissionPrompt ForCameraSource(SysdDialog dialog, IStrings strings)
    {
        var label = Isolate(string.IsNullOrWhiteSpace(dialog.Label) ? dialog.Package : dialog.Label);
        return new PermissionPrompt(
            strings.Get("CameraSourceWindowTitle"),
            strings.Format("CameraSourceAsk", label),
            [],
            dialog.Label,
            dialog.Package,
            dialog.IconPngPath,
            [
                new(strings.Get("CameraSourceUseCamera"), DialogChoice.CameraUse),
                new(strings.Get("CameraSourceChooseImage"), DialogChoice.CameraChooseImage),
                new(strings.Get("CameraSourceCancel"), DialogChoice.Dismissed),
            ]);
    }

    /// <summary>First-strong isolation (U+2068 ... U+2069): a Latin label reads correctly inside a Hebrew sentence and the reverse.</summary>
    /// <summary>Isolates a name as its own direction inside a sentence (FSI, PDI).</summary>
    internal static string Isolate(string s) => "⁨" + s + "⁩";
}
