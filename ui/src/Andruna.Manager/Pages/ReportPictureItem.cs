using System.Runtime.InteropServices;
using System.Runtime.InteropServices.WindowsRuntime;
using Andruna.Manager.Core.Diagnostics;
using Andruna.Manager.Core.Mvvm;
using Andruna.Manager.Localization;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using Windows.Graphics.Imaging;
using Windows.Storage.Streams;

namespace Andruna.Manager.Pages;

/// <summary>
/// A picture on the report page (ADR 0261): decoded to pixels and encoded
/// again here, so nothing of the file it came from is sent but how it
/// looks. What the user hides is erased from the pixels.
/// </summary>
public sealed partial class ReportPictureItem : ObservableObject
{
    private byte[] _pixels;
    private WriteableBitmap _shown;

    private ReportPictureItem(byte[] pixels, int width, int height, ReportPicture sent)
    {
        (_pixels, Width, Height, Sent) = (pixels, width, height, sent);
        _shown = Render();
    }

    public int Width { get; }

    public int Height { get; }

    /// <summary>The bytes that are sent.</summary>
    public ReportPicture Sent { get; private set; }

    /// <summary>What the page shows: the pixels that are sent.</summary>
    public ImageSource Shown => _shown;

    public event Action<ReportPictureItem>? HideRequested;

    public event Action<ReportPictureItem>? RemoveRequested;

    public void OnHide() => HideRequested?.Invoke(this);

    public void OnRemove() => RemoveRequested?.Invoke(this);

    /// <summary>The name for screen readers.</summary>
    public override string ToString() => Loc.Get("ReportPictureName");

    /// <summary>Decodes a picture file; null when it is none, is too large, or cannot be made small enough.</summary>
    public static async Task<ReportPictureItem?> LoadAsync(IRandomAccessStream source)
    {
        if (source.Size > ReportPictures.MaxSourceBytes)
        {
            return null;
        }

        byte[] pixels;
        int width, height;
        try
        {
            var decoder = await BitmapDecoder.CreateAsync(source);
            if ((long)decoder.PixelWidth * decoder.PixelHeight > ReportPictures.MaxSourcePixels)
            {
                return null;
            }

            // Scaled before it is turned: the oriented size only swaps the sides.
            (width, height) = ReportPictures.Fit((int)decoder.OrientedPixelWidth, (int)decoder.OrientedPixelHeight);
            var turned = decoder.OrientedPixelWidth != decoder.PixelWidth;
            var transform = new BitmapTransform
            {
                ScaledWidth = (uint)(turned ? height : width),
                ScaledHeight = (uint)(turned ? width : height),
                InterpolationMode = BitmapInterpolationMode.Fant,
            };
            var data = await decoder.GetPixelDataAsync(
                BitmapPixelFormat.Bgra8, BitmapAlphaMode.Premultiplied, transform, ExifOrientationMode.RespectExifOrientation, ColorManagementMode.ColorManageToSRgb);
            pixels = data.DetachPixelData();
        }
        catch (Exception e) when (e is COMException or ArgumentException or IOException or OutOfMemoryException)
        {
            return null;
        }

        ReportPictures.Flatten(pixels);
        return await EncodeAsync(pixels, width, height) is { } sent ? new ReportPictureItem(pixels, width, height, sent) : null;
    }

    /// <summary>
    /// Erases <paramref name="rects"/> from the picture; it cannot be undone.
    /// What is shown and what is sent change together. False, or an
    /// exception, means neither did: the caller drops the picture.
    /// </summary>
    public async Task<bool> BlackOutAsync(IReadOnlyList<PixelRect> rects)
    {
        var pixels = (byte[])_pixels.Clone();
        ReportPictures.BlackOut(pixels, Width, Height, rects);
        if (await EncodeAsync(pixels, Width, Height) is not { } sent)
        {
            return false;
        }

        (_pixels, Sent) = (pixels, sent);
        _shown = Render();
        OnPropertyChanged(nameof(Shown));
        return true;
    }

    private WriteableBitmap Render()
    {
        var bitmap = new WriteableBitmap(Width, Height);
        _pixels.CopyTo(bitmap.PixelBuffer);
        bitmap.Invalidate();
        return bitmap;
    }

    /// <summary>A PNG when it is small enough (text stays sharp), else a JPEG of falling quality.</summary>
    private static async Task<ReportPicture?> EncodeAsync(byte[] pixels, int width, int height)
    {
        foreach (var quality in new[] { 0f, 0.9f, 0.75f, 0.5f, 0.3f })
        {
            using var stream = new InMemoryRandomAccessStream();
            var encoder = quality == 0
                ? await BitmapEncoder.CreateAsync(BitmapEncoder.PngEncoderId, stream)
                : await BitmapEncoder.CreateAsync(BitmapEncoder.JpegEncoderId, stream, new BitmapPropertySet
                {
                    ["ImageQuality"] = new BitmapTypedValue(quality, Windows.Foundation.PropertyType.Single),
                });
            encoder.SetPixelData(BitmapPixelFormat.Bgra8, BitmapAlphaMode.Ignore, (uint)width, (uint)height, 96, 96, pixels);
            await encoder.FlushAsync();
            var bytes = new byte[stream.Size];
            stream.Seek(0);
            await stream.ReadAsync(bytes.AsBuffer(), (uint)bytes.Length, InputStreamOptions.None);
            if (ReportPictures.Strip(bytes) is { } picture)
            {
                return picture;
            }
        }

        return null;
    }
}
