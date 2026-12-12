using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Sysd;

namespace Andruna.Manager.Core.Dialogs;

/// <summary>
/// The question to save a password as the user reads it (ADR 0208): for
/// which app, the user name it goes with, and the answers. The password
/// itself is not shown.
/// </summary>
public sealed record SavePasswordPrompt(
    string WindowTitle,
    string Question,
    string User,
    string Note,
    string IconPngPath,
    IReadOnlyList<PromptButton> Buttons)
{
    public static SavePasswordPrompt For(SysdDialog dialog, IStrings strings)
    {
        var body = (DialogBody.SavePassword)dialog.Body;
        var label = string.IsNullOrWhiteSpace(dialog.Label) ? dialog.Package : dialog.Label;
        return new SavePasswordPrompt(
            strings.Get("SavePasswordWindowTitle"),
            body.Update ? strings.Format("SavePasswordUpdateQuestion", label) : strings.Format("SavePasswordQuestion", label),
            body.User,
            strings.Get("SavePasswordNote"),
            dialog.IconPngPath,
            [
                new(strings.Get(body.Update ? "SavePasswordUpdate" : "SavePasswordSave"), DialogChoice.PasswordSave),
                new(strings.Get("SavePasswordNotNow"), DialogChoice.Dismissed),
                new(strings.Get("SavePasswordNever"), DialogChoice.PasswordNever),
            ]);
    }

    public override string ToString() => $"SavePasswordPrompt {{ {Question} }}";
}
