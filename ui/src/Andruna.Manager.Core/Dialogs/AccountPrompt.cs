using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Sysd;

namespace Andruna.Manager.Core.Dialogs;

/// <summary>
/// Which of the user's accounts an app gets (ADR 0238), in the chooser's
/// window: the app's name in the question, one entry per account with whose
/// account it is. And whether an app gets access to one (ADR 0245), in the
/// permission request's window.
/// </summary>
public static class AccountPrompt
{
    public static ChooserPrompt For(SysdDialog dialog, IStrings strings)
    {
        var body = (DialogBody.Accounts)dialog.Body;
        var label = string.IsNullOrWhiteSpace(dialog.Label) ? dialog.Package : dialog.Label;
        return new ChooserPrompt(
            strings.Get("AccountWindowTitle"),
            strings.Format("AccountHeading", label),
            body.Names.Select((name, i) => new ChooserEntry(
                name, i < body.Apps.Count && body.Apps[i].Length > 0 ? body.Apps[i] : strings.Get("AccountGoogle"), string.Empty, (ushort)(i + 1), false)
            {
                Glyph = "\uE77B",
            }).ToList(),
            false);
    }

    /// <summary>The question about one account; the names are isolated as their own direction.</summary>
    public static PermissionPrompt ForAccess(SysdDialog dialog, IStrings strings)
    {
        var body = (DialogBody.AccountAccess)dialog.Body;
        var label = PermissionPrompt.Isolate(string.IsNullOrWhiteSpace(dialog.Label) ? dialog.Package : dialog.Label);
        return new PermissionPrompt(
            strings.Get("PermissionWindowTitle"),
            strings.Format("AccountAccessAsk", label, PermissionPrompt.Isolate(body.App)),
            [strings.Format("AccountAccessDetail", PermissionPrompt.Isolate(body.Account), PermissionPrompt.Isolate(body.App))],
            dialog.Label,
            dialog.Package,
            dialog.IconPngPath,
            [
                new(strings.Get("PermissionAllow"), DialogChoice.Allow),
                new(strings.Get("PermissionDeny"), DialogChoice.Deny),
            ]);
    }
}
