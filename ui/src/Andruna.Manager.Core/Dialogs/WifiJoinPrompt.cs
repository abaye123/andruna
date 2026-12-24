using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Sysd;

namespace Andruna.Manager.Core.Dialogs;

/// <summary>
/// Whether the PC joins a Wi-Fi network for an app (ADR 0267), in the
/// chooser's window: the app's name in the question, what happens to the
/// PC's own connection meanwhile, and one entry per network. A click on one
/// joins it; "Cancel" joins none.
/// </summary>
public static class WifiJoinPrompt
{
    public static ChooserPrompt For(SysdDialog dialog, IStrings strings)
    {
        var body = (DialogBody.WifiJoin)dialog.Body;
        var label = string.IsNullOrWhiteSpace(dialog.Label) ? dialog.Package : dialog.Label;
        return new ChooserPrompt(
            strings.Get("WifiJoinWindowTitle"),
            body.Networks.Count == 1
                ? strings.Format("WifiJoinHeadingOne", label, Name(body.Networks[0], strings))
                : strings.Format("WifiJoinHeadingMany", label),
            body.Networks.Select((n, i) => new ChooserEntry(
                Name(n, strings),
                strings.Get(n.Bars == WifiJoinNetwork.NotHeard ? "WifiJoinNotHeard" : n.Secured ? "WifiJoinSecured" : "WifiJoinOpen"),
                string.Empty,
                (ushort)(i + 1),
                false)
            {
                Glyph = Glyph(n.Bars),
            }).ToList(),
            false)
        {
            Message = strings.Get(body.Leaves ? "WifiJoinLeaves" : "WifiJoinStays"),
        };
    }

    private static string Name(WifiJoinNetwork n, IStrings strings) =>
        string.IsNullOrWhiteSpace(n.Name) ? strings.Get("WifiJoinHiddenName") : n.Name;

    /// <summary>Wi-Fi with that many bars (Segoe Fluent Icons).</summary>
    private static string Glyph(byte bars) => bars switch
    {
        0 or 1 => "\uE872",
        2 => "\uE873",
        3 => "\uE874",
        _ => "\uE701",
    };
}
