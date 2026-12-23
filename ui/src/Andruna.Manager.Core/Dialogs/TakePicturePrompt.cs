using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Sysd;

namespace Andruna.Manager.Core.Dialogs;

/// <summary>A size and rate one of the PC's cameras gives.</summary>
public readonly record struct CameraFormat(uint Width, uint Height, double FramesPerSecond);

/// <summary>
/// The camera window as the user reads it (ADR 0240): an app asked the
/// camera app for a picture.
/// </summary>
public sealed record TakePicturePrompt(
    string WindowTitle,
    string Heading,
    string Starting,
    string NoCamera,
    string NotAllowed,
    string Failed,
    string Settings,
    string Take,
    string Use,
    string Again,
    string Switch,
    string ChooseImage,
    string Cancel,
    bool OfferImage,
    string Folder)
{
    /// <summary>The name of the picture in <see cref="Folder"/>.</summary>
    public const string FileName = "picture.jpg";

    public static TakePicturePrompt For(SysdDialog dialog, IStrings strings)
    {
        var body = (DialogBody.TakePicture)dialog.Body;
        var label = string.IsNullOrWhiteSpace(dialog.Label) ? dialog.Package : dialog.Label;
        return new TakePicturePrompt(
            strings.Get("TakePictureWindowTitle"),
            strings.Format("TakePictureHeading", label),
            strings.Get("TakePictureStarting"),
            strings.Get("TakePictureNoCamera"),
            strings.Get("TakePictureNotAllowed"),
            strings.Get("TakePictureFailed"),
            strings.Get("TakePictureSettings"),
            strings.Get("TakePictureTake"),
            strings.Get("TakePictureUse"),
            strings.Get("TakePictureAgain"),
            strings.Get("TakePictureSwitch"),
            strings.Get("CameraSourceChooseImage"),
            strings.Get("CameraSourceCancel"),
            body.Image,
            body.Folder);
    }

    /// <summary>
    /// The format to take a picture with: the most pixels, then the highest
    /// rate; -1 without any. <paramref name="live"/>: the camera shows its
    /// preview in the same format, so a rate too low to aim with is passed
    /// over when there is another.
    /// </summary>
    public static int Best(IReadOnlyList<CameraFormat> formats, bool live)
    {
        const double smooth = 15;
        var best = -1;
        for (var i = 0; i < formats.Count; i++)
        {
            if (best < 0 || Rank(formats[i]).CompareTo(Rank(formats[best])) > 0)
            {
                best = i;
            }
        }

        return best;

        (bool, ulong, double) Rank(CameraFormat f) =>
            (!live || f.FramesPerSecond >= smooth, (ulong)f.Width * f.Height, f.FramesPerSecond);
    }
}
