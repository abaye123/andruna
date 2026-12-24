using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Core.Dialogs;

/// <summary>One app of a <see cref="ChooserPrompt"/>.</summary>
/// <param name="Text">The app's name.</param>
/// <param name="Detail">What the app calls this activity, or that it is a Windows app; may be empty.</param>
/// <param name="Choice">The answer that names it.</param>
/// <param name="CanAlways">It can be kept ("Always"); its app's page clears that.</param>
public sealed record ChooserEntry(string Text, string Detail, string IconPngPath, ushort Choice, bool CanAlways)
{
    /// <summary>What is drawn without an icon (Segoe Fluent Icons).</summary>
    public string Glyph { get; init; } = "\uE8A7";
}

/// <summary>
/// The chooser as the user reads it (ADR 0187): the app's own title, or
/// "Open with", and the apps that take what it opens or shares. A click on
/// one answers. When no app was named as the one to ask for,
/// <see cref="OfferAlways"/> adds a box to keep the answer.
/// </summary>
public sealed record ChooserPrompt(
    string WindowTitle,
    string Heading,
    IReadOnlyList<ChooserEntry> Entries,
    bool OfferAlways)
{
    /// <summary>What a choice means for the PC, under the heading; may be empty.</summary>
    public string Message { get; init; } = string.Empty;

    public bool Equals(ChooserPrompt? other) => other is not null &&
        (WindowTitle, Heading, Message, OfferAlways) == (other.WindowTitle, other.Heading, other.Message, other.OfferAlways) &&
        Entries.SequenceEqual(other.Entries);

    public override int GetHashCode() => Heading.GetHashCode(StringComparison.Ordinal);

    private const string WindowsGlyph = "\uE8A7";

    /// <summary>
    /// The picture of an activity Andruna has itself (sysd's chooser::CAMERA
    /// and FILES), null for any other.
    /// </summary>
    private static string? Own(string activity) => activity switch
    {
        "com.android.camera.CameraActivity" => "\uE722",
        "com.android.documentsui.picker.PickActivity" => "\uE8B7",
        _ => null,
    };

    public static ChooserPrompt For(SysdDialog dialog, IStrings strings)
    {
        var body = (DialogBody.Chooser)dialog.Body;
        var entries = body.Targets.Select((t, i) => new ChooserEntry(
            string.IsNullOrWhiteSpace(t.Label) ? t.Package : t.Label,
            t.Package.Length == 0 && Own(t.Activity) is null ? strings.Get("ChooserWindowsApp") : t.Detail,
            t.IconPngPath,
            (ushort)(i + 1),
            t.Package.Length > 0)
        {
            Glyph = Own(t.Activity) ?? WindowsGlyph,
        }).ToList();
        var heading = entries.Count == 0 ? strings.Get("ChooserNoApps")
            : string.IsNullOrWhiteSpace(body.Title) ? strings.Get("ChooserOpenWith")
            : body.Title.Trim();
        return new ChooserPrompt(
            strings.Get("ChooserWindowTitle"),
            heading,
            entries,
            body.OfferAlways && entries.Any(e => e.CanAlways));
    }

    /// <summary>What a click on <paramref name="entry"/> answers, or null when "Always" does not go with it.</summary>
    public ushort? Answer(ChooserEntry entry, bool always) =>
        !always || !OfferAlways ? entry.Choice
        : entry.CanAlways ? (ushort)(entry.Choice | DialogChoice.ChooserAlways)
        : null;
}
