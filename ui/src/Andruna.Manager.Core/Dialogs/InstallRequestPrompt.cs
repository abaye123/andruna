using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Core.Dialogs;

/// <summary>One permission in the install question: what it allows, and whether the installed version does not request it.</summary>
public sealed record InstallPermissionLine(string Name, string Description, bool IsNew);

/// <summary>
/// An app's request to install, update or uninstall another app (ADR 0211),
/// or the message that an install it asked for failed,
/// as the user reads it: which app asks (<see cref="RequesterLabel"/>,
/// <see cref="RequesterIconPngPath"/>), the app it is about with its icon and
/// version, the permissions it requests (new ones marked, for an update),
/// what Andruna checked, and the answers. No answer is the default; closing
/// the window is <see cref="DialogChoice.Dismissed"/> ("Cancel").
/// </summary>
public sealed record InstallRequestPrompt(
    string WindowTitle,
    string Question,
    string RequesterLabel,
    string RequesterIconPngPath,
    string AppLabel,
    string AppIconPngPath,
    string VersionLine,
    string PermissionsHeader,
    IReadOnlyList<InstallPermissionLine> Permissions,
    string NewMark,
    string Note,
    IReadOnlyList<PromptButton> Buttons,
    bool IsUninstall)
{
    /// <summary>
    /// The apps of a request for several at once, each as its own request
    /// shows it (then <see cref="AppLabel"/> and the permissions here are empty).
    /// </summary>
    public IReadOnlyList<InstallRequestPrompt> Apps { get; init; } = [];

    public bool Equals(InstallRequestPrompt? other) => other is not null &&
        (WindowTitle, Question, RequesterLabel, RequesterIconPngPath, AppLabel, AppIconPngPath, VersionLine, PermissionsHeader, NewMark, Note, IsUninstall) ==
        (other.WindowTitle, other.Question, other.RequesterLabel, other.RequesterIconPngPath, other.AppLabel, other.AppIconPngPath, other.VersionLine,
            other.PermissionsHeader, other.NewMark, other.Note, other.IsUninstall) &&
        Permissions.SequenceEqual(other.Permissions) && Buttons.SequenceEqual(other.Buttons) && Apps.SequenceEqual(other.Apps);

    public override int GetHashCode() => Question.GetHashCode(StringComparison.Ordinal);

    /// <summary>The prompt for an install, uninstall or failed install dialog (types 8, 9, 10 and 16).</summary>
    public static InstallRequestPrompt For(SysdDialog dialog, IStrings strings)
    {
        var requester = string.IsNullOrWhiteSpace(dialog.Label) ? dialog.Package : dialog.Label;
        switch (dialog.Body)
        {
            case DialogBody.Install i:
                return ForInstall(dialog, requester, i, strings);
            case DialogBody.InstallSet set:
                return new InstallRequestPrompt(
                    strings.Get("InstallRequestSetWindowTitle"),
                    strings.Format("InstallRequestAskSet", requester),
                    requester,
                    dialog.IconPngPath,
                    string.Empty,
                    string.Empty,
                    string.Empty,
                    string.Empty,
                    [],
                    string.Empty,
                    strings.Get("InstallRequestSetNote"),
                    [
                        new(strings.Get("InstallRequestInstall"), DialogChoice.Install),
                        new(strings.Get("InstallRequestCancel"), DialogChoice.Dismissed),
                    ],
                    false)
                {
                    Apps = [.. set.Apps.Select(a => ForInstall(dialog, requester, a, strings))],
                };
            case DialogBody.Uninstall u:
                var app = string.IsNullOrWhiteSpace(u.Label) ? u.Package : u.Label;
                return new InstallRequestPrompt(
                    strings.Get("UninstallRequestWindowTitle"),
                    strings.Format("UninstallRequestAsk", requester, app),
                    requester,
                    dialog.IconPngPath,
                    app,
                    u.IconPngPath,
                    string.Empty,
                    string.Empty,
                    [],
                    string.Empty,
                    strings.Get("UninstallRequestNote"),
                    [
                        new(strings.Get("UninstallRequestUninstall"), DialogChoice.Uninstall),
                        new(strings.Get("InstallRequestCancel"), DialogChoice.Dismissed),
                    ],
                    true);
            case DialogBody.InstallFailed f:
                return ForFailure(dialog, requester, f, strings);
            default:
                throw new ArgumentException("not an install or uninstall dialog", nameof(dialog));
        }
    }

    private static InstallRequestPrompt ForInstall(SysdDialog dialog, string requester, DialogBody.Install i, IStrings strings)
    {
        var app = string.IsNullOrWhiteSpace(i.Label) ? i.Package : i.Label;
        var update = i.IsUpdate;
        var version = Version(i.VersionName, i.VersionCode);
        var versionLine = update
            ? strings.Format("InstallRequestVersionUpdate", Version(i.InstalledVersionName, i.InstalledVersionCode), version)
            : strings.Format("InstallRequestVersion", version);
        var fresh = new HashSet<string>(i.NewPermissions, StringComparer.Ordinal);
        var lines = DescribePermissions(i, strings)
            .Select(p => new InstallPermissionLine(p.Name, p.Description, update && fresh.Contains(p.Name)))
            // New ones first, so an update shows what changes.
            .OrderByDescending(p => p.IsNew)
            .ToList();
        return new InstallRequestPrompt(
            strings.Get(update ? "InstallRequestUpdateWindowTitle" : "InstallRequestWindowTitle"),
            strings.Format(update ? "InstallRequestAskUpdate" : "InstallRequestAsk", requester, app),
            requester,
            dialog.IconPngPath,
            app,
            i.IconPngPath,
            versionLine,
            strings.Get(lines.Count > 0 ? "InstallRequestPermissions" : "InstallRequestNoPermissions"),
            lines,
            strings.Get("InstallRequestNew"),
            i.HasNewerData
                ? InstallViewModel.NewerData(strings, i.VersionName, i.VersionCode, i.NewerDataVersionName, i.NewerDataVersionCode)
                : strings.Get(update ? "InstallRequestUpdateNote" : "InstallRequestNote"),
            // The first button has the focus: Enter must delete nothing.
            i.HasNewerData
                ? [
                    new(strings.Get("InstallRequestCancel"), DialogChoice.Dismissed),
                    new(strings.Get("InstallActionDeleteData"), DialogChoice.InstallDeletingData),
                ]
                : [
                    new(strings.Get(update ? "InstallRequestUpdate" : "InstallRequestInstall"), DialogChoice.Install),
                    new(strings.Get("InstallRequestCancel"), DialogChoice.Dismissed),
                ],
            false);
    }

    /// <summary>
    /// "App not installed", with why by PackageInstaller's public status, as
    /// Android's installer says it. The app is shown only when it is known.
    /// </summary>
    private static InstallRequestPrompt ForFailure(SysdDialog dialog, string requester, DialogBody.InstallFailed f, IStrings strings)
    {
        var app = string.IsNullOrWhiteSpace(f.Label) ? f.Package : f.Label;
        var why = f.Status switch
        {
            StatusBlocked => "InstallFailedBlocked",
            StatusInvalid => "InstallFailedInvalid",
            StatusConflict => "InstallFailedConflict",
            StatusStorage => "InstallFailedStorage",
            StatusIncompatible => "InstallFailedIncompatible",
            _ => "InstallFailedOther",
        };
        return new InstallRequestPrompt(
            strings.Get("InstallFailedWindowTitle"),
            app.Length > 0 ? strings.Format("InstallFailedApp", app) : strings.Format("InstallFailedFrom", requester),
            requester,
            dialog.IconPngPath,
            app,
            f.IconPngPath,
            string.Empty,
            string.Empty,
            [],
            string.Empty,
            strings.Get(why),
            [new(strings.Get("InstallFailedOk"), DialogChoice.Dismissed)],
            false);
    }

    /// <summary>PackageInstaller.STATUS_FAILURE_BLOCKED and the other public failure codes.</summary>
    public const int StatusBlocked = 2;
    public const int StatusInvalid = 4;
    public const int StatusConflict = 5;
    public const int StatusStorage = 6;
    public const int StatusIncompatible = 7;

    /// <summary>The permissions as the app page names them, without the app's own.</summary>
    private static IReadOnlyList<PermissionItem> DescribePermissions(DialogBody.Install i, IStrings strings) =>
        ViewModels.Permissions.Describe(i.Permissions, strings, i.Package);

    /// <summary>A version as the user reads it: its name, else its code.</summary>
    private static string Version(string name, ulong code) => name.Length > 0 ? name : code.ToString(System.Globalization.CultureInfo.InvariantCulture);

    public override string ToString() => $"InstallRequestPrompt {{ {Question} }}";
}
