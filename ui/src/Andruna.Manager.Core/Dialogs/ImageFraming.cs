using System.Globalization;
using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Sysd;

namespace Andruna.Manager.Core.Dialogs;

/// <summary>
/// The framing window as the user reads it (ADR 0252): what part of the
/// image they chose in place of a camera an app gets.
/// </summary>
public sealed record FrameImagePrompt(
    string WindowTitle,
    string Heading,
    string Hint,
    string ImageName,
    string Zoom,
    string Turn,
    string Use,
    string Cancel,
    string Path,
    uint Width,
    uint Height)
{
    public static FrameImagePrompt For(SysdDialog dialog, IStrings strings)
    {
        var body = (DialogBody.FrameImage)dialog.Body;
        var label = string.IsNullOrWhiteSpace(dialog.Label) ? dialog.Package : dialog.Label;
        return new FrameImagePrompt(
            strings.Get("FrameImageWindowTitle"),
            strings.Format("FrameImageHeading", label),
            strings.Get("FrameImageHint"),
            strings.Get("FrameImageName"),
            strings.Get("FrameImageZoom"),
            strings.Get("FrameImageTurn"),
            strings.Get("TakePictureUse"),
            strings.Get("CameraSourceCancel"),
            body.Path,
            body.Width,
            body.Height);
    }
}

/// <summary>A rectangle in parts of the frame it lies in.</summary>
public readonly record struct FramePart(double Left, double Top, double Width, double Height);

/// <summary>
/// An image in the frame of a camera: turned by quarters, zoomed from the
/// whole image in the frame, and moved without uncovering the frame more
/// than the whole image does. The app gets what the frame shows.
/// </summary>
public sealed class ImageFraming
{
    public const double MaxZoom = 10;
    private const int Unit = 65536;
    private readonly double _imageWidth;
    private readonly double _imageHeight;
    private readonly double _shape;

    // The point of the turned image at the frame's centre, 0 to 1.
    private double _x = 0.5;
    private double _y = 0.5;

    /// <param name="imageWidth">The upright image's width.</param>
    /// <param name="imageHeight">Its height.</param>
    /// <param name="width">The width of what the app gets; 0: the shape is the image's own.</param>
    /// <param name="height">Its height.</param>
    public ImageFraming(double imageWidth, double imageHeight, uint width, uint height)
    {
        _imageWidth = Math.Max(imageWidth, 1);
        _imageHeight = Math.Max(imageHeight, 1);
        _shape = width == 0 || height == 0 ? 0 : (double)width / height;
    }

    /// <summary>Quarters clockwise, 0 to 3.</summary>
    public int Turns { get; private set; }

    /// <summary>1 shows the whole image.</summary>
    public double Zoom { get; private set; } = 1;

    /// <summary>The frame's width over its height.</summary>
    public double Shape => _shape == 0 ? TurnedShape : _shape;

    private double TurnedShape => Turns % 2 == 0 ? _imageWidth / _imageHeight : _imageHeight / _imageWidth;

    /// <summary>Where the turned image lies, in parts of the frame.</summary>
    public FramePart Image
    {
        get
        {
            var ratio = TurnedShape / Shape;
            var w = Math.Min(1, ratio) * Zoom;
            var h = Math.Min(1, 1 / ratio) * Zoom;
            return new FramePart(0.5 - (_x * w), 0.5 - (_y * h), w, h);
        }
    }

    /// <summary>Turns the image a quarter clockwise; what is at the centre stays there.</summary>
    public void Turn()
    {
        Turns = (Turns + 1) % 4;
        (_x, _y) = (1 - _y, _x);
        Clamp();
    }

    /// <summary>Moves the image by parts of the frame.</summary>
    public void Move(double dx, double dy)
    {
        var i = Image;
        _x -= dx / i.Width;
        _y -= dy / i.Height;
        Clamp();
    }

    /// <summary>Zooms to <paramref name="zoom"/>; the point of the frame at <paramref name="atX"/>, <paramref name="atY"/> stays.</summary>
    public void ZoomTo(double zoom, double atX = 0.5, double atY = 0.5)
    {
        var before = Image;
        Zoom = double.IsFinite(zoom) ? Math.Clamp(zoom, 1, MaxZoom) : Zoom;
        var after = Image;
        _x += (atX - 0.5) * ((1 / before.Width) - (1 / after.Width));
        _y += (atY - 0.5) * ((1 / before.Height) - (1 / after.Height));
        Clamp();
    }

    /// <summary>
    /// The part of the image the frame shows, as sysd reads it:
    /// quarters, left, top, width and height in 1/65536 of the turned image.
    /// </summary>
    public string Answer()
    {
        var i = Image;
        var (left, width) = Shown(i.Left, i.Width);
        var (top, height) = Shown(i.Top, i.Height);
        return string.Create(CultureInfo.InvariantCulture, $"{Turns} {left} {top} {width} {height}");

        static (int At, int Length) Shown(double at, double length)
        {
            var from = (int)Math.Clamp(Math.Round(-at / length * Unit), 0, Unit - 1);
            var to = (int)Math.Clamp(Math.Round((1 - at) / length * Unit), from + 1, Unit);
            return (from, to - from);
        }
    }

    private void Clamp()
    {
        var i = Image;
        _x = Inside(_x, i.Width);
        _y = Inside(_y, i.Height);

        // An image smaller than the frame lies in its middle.
        static double Inside(double at, double length) =>
            length <= 1 ? 0.5 : Math.Clamp(at, 0.5 / length, 1 - (0.5 / length));
    }
}
