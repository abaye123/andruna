using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Sysd;

namespace Andruna.Manager.Core.Dialogs;

/// <summary>
/// Which of the user's accounts an app gets (ADR 0238), in the chooser's
/// window: the app's name in the question, one entry per account.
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
                name, strings.Get("AccountGoogle"), string.Empty, (ushort)(i + 1), false)
            {
                Glyph = "\uE77B",
            }).ToList(),
            false);
    }
}
