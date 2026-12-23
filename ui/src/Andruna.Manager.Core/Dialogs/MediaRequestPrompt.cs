using System.Globalization;
using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Sysd;

namespace Andruna.Manager.Core.Dialogs;

/// <summary>
/// Whether an app may change, delete, trash or mark files of other apps (ADR
/// 0255), in the permission request's window: the app and what it asks in
/// the question, the first files by name below it.
/// </summary>
public static class MediaRequestPrompt
{
    /// <summary>How many names are shown.</summary>
    private const int MaxNames = 5;

    public static PermissionPrompt For(SysdDialog dialog, IStrings strings)
    {
        var body = (DialogBody.MediaRequest)dialog.Body;
        var label = PermissionPrompt.Isolate(string.IsNullOrWhiteSpace(dialog.Label) ? dialog.Package : dialog.Label);
        var count = body.Count.ToString(CultureInfo.CurrentCulture);
        // An action this manager does not know is asked as the widest.
        var key = body.Action switch
        {
            MediaAction.Write => "MediaAskWrite",
            MediaAction.Trash => "MediaAskTrash",
            MediaAction.Untrash => "MediaAskUntrash",
            MediaAction.Favorite => "MediaAskFavorite",
            MediaAction.Unfavorite => "MediaAskUnfavorite",
            _ => "MediaAskDelete",
        };
        var question = body.Count == 1 ? strings.Format(key + "One", label) : strings.Format(key, label, count);
        var details = body.Names.Take(MaxNames).Select(PermissionPrompt.Isolate).ToList();
        if (body.Count > details.Count)
        {
            details.Add(strings.Format("MediaMoreFiles", (body.Count - details.Count).ToString(CultureInfo.CurrentCulture)));
        }

        if (key == "MediaAskDelete")
        {
            details.Add(strings.Get("MediaDeleteDetail"));
        }

        return new PermissionPrompt(
            strings.Get("PermissionWindowTitle"),
            question,
            details,
            dialog.Label,
            dialog.Package,
            dialog.IconPngPath,
            [
                new(strings.Get("PermissionAllow"), DialogChoice.Allow),
                new(strings.Get("PermissionDeny"), DialogChoice.Deny),
            ]);
    }
}
