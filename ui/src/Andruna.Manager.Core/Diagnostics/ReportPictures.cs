using System.Buffers.Binary;
using System.Text;

namespace Andruna.Manager.Core.Diagnostics;

/// <summary>A picture as it is sent: a PNG or a JPEG without metadata.</summary>
public sealed record ReportPicture(byte[] Bytes, string MediaType);

/// <summary>A rectangle in the pixels of a picture.</summary>
public readonly record struct PixelRect(int X, int Y, int Width, int Height);

/// <summary>
/// The pictures of a report (ADR 0261): the limits, which are the report
/// worker's (services/report-worker/src/pictures.js), and the work on their
/// pixels and bytes. Pixels are BGRA, 4 bytes each, rows without padding.
/// </summary>
public static class ReportPictures
{
    public const int MaxCount = 4;

    /// <summary>The file name of the picture at <paramref name="index"/> wherever a report is saved.</summary>
    public static string FileName(ReportPicture picture, int index) =>
        $"{index + 1}{(picture.MediaType == "image/png" ? ".png" : ".jpg")}";

    /// <summary>The most bytes of one picture as it is sent.</summary>
    public const int MaxBytes = 1024 * 1024;

    /// <summary>The longest side of a picture as it is sent; a larger one is scaled down.</summary>
    public const int MaxSide = 1920;

    /// <summary>The largest file taken, and the most pixels: beyond them nothing is decoded.</summary>
    public const long MaxSourceBytes = 64L * 1024 * 1024;

    public const long MaxSourcePixels = 100_000_000;

    private static readonly byte[] PngSignature = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];

    /// <summary>The PNG chunks the worker takes; the rest (texts, times, EXIF, profiles) is dropped.</summary>
    private static readonly HashSet<string> PngChunks = ["IHDR", "PLTE", "IDAT", "IEND", "tRNS", "gAMA", "cHRM", "sRGB", "sBIT", "pHYs", "bKGD"];

    /// <summary>The size of a picture with its longest side at most <paramref name="maxSide"/>, never enlarged.</summary>
    public static (int Width, int Height) Fit(int width, int height, int maxSide = MaxSide)
    {
        var longest = Math.Max(width, height);
        return longest <= maxSide
            ? (width, height)
            : (Math.Max(1, (int)Math.Round((double)width * maxSide / longest)), Math.Max(1, (int)Math.Round((double)height * maxSide / longest)));
    }

    /// <summary>Puts premultiplied pixels on white and makes them opaque, so nothing hides behind transparency.</summary>
    public static void Flatten(byte[] bgra)
    {
        for (var i = 0; i + 3 < bgra.Length; i += 4)
        {
            var white = 255 - bgra[i + 3];
            bgra[i] = (byte)Math.Min(255, bgra[i] + white);
            bgra[i + 1] = (byte)Math.Min(255, bgra[i + 1] + white);
            bgra[i + 2] = (byte)Math.Min(255, bgra[i + 2] + white);
            bgra[i + 3] = 255;
        }
    }

    /// <summary>
    /// The pixels a rectangle drawn on a picture shown at
    /// <paramref name="scale"/> covers: from any corner to any other, every
    /// pixel it touches, cut at the picture's edges. Null: none.
    /// </summary>
    public static PixelRect? Covered(double x1, double y1, double x2, double y2, double scale, int width, int height)
    {
        var left = (int)Math.Clamp(Math.Floor(Math.Min(x1, x2) / scale), 0, width);
        var top = (int)Math.Clamp(Math.Floor(Math.Min(y1, y2) / scale), 0, height);
        var right = (int)Math.Clamp(Math.Ceiling(Math.Max(x1, x2) / scale), 0, width);
        var bottom = (int)Math.Clamp(Math.Ceiling(Math.Max(y1, y2) / scale), 0, height);
        return right > left && bottom > top ? new PixelRect(left, top, right - left, bottom - top) : null;
    }

    /// <summary>Makes the pixels of <paramref name="rects"/> black: what was there is gone, not covered.</summary>
    public static void BlackOut(byte[] bgra, int width, int height, IEnumerable<PixelRect> rects)
    {
        foreach (var r in rects)
        {
            var left = Math.Clamp(r.X, 0, width);
            var right = Math.Clamp(r.X + r.Width, left, width);
            for (var y = Math.Max(0, r.Y); y < Math.Min(height, r.Y + r.Height); y++)
            {
                var row = bgra.AsSpan(((y * width) + left) * 4, (right - left) * 4);
                row.Clear();
                for (var a = 3; a < row.Length; a += 4)
                {
                    row[a] = 255;
                }
            }
        }
    }

    /// <summary>
    /// An encoded PNG or JPEG without everything that does not say how its
    /// pixels look, as the worker takes it; null when it is neither, is
    /// damaged or is larger than <see cref="MaxBytes"/>.
    /// </summary>
    public static ReportPicture? Strip(byte[] encoded)
    {
        var (bytes, type) = encoded.AsSpan().StartsWith(PngSignature) ? (StripPng(encoded), "image/png")
            : encoded is [0xFF, 0xD8, ..] ? (StripJpeg(encoded), "image/jpeg")
            : (null, string.Empty);
        return bytes is { Length: <= MaxBytes } ? new ReportPicture(bytes, type) : null;
    }

    private static byte[]? StripPng(byte[] png)
    {
        using var result = new MemoryStream(png.Length);
        result.Write(PngSignature);
        var at = PngSignature.Length;
        while (at + 12 <= png.Length)
        {
            var next = at + 12L + BinaryPrimitives.ReadUInt32BigEndian(png.AsSpan(at));
            if (next > png.Length)
            {
                return null;
            }

            var name = Encoding.Latin1.GetString(png, at + 4, 4);
            if (PngChunks.Contains(name))
            {
                result.Write(png, at, (int)next - at);
            }

            if (name == "IEND")
            {
                return result.ToArray();
            }

            at = (int)next;
        }

        return null;
    }

    private static byte[]? StripJpeg(byte[] jpeg)
    {
        using var result = new MemoryStream(jpeg.Length);
        result.Write(jpeg, 0, 2);
        var at = 2;
        while (at + 4 <= jpeg.Length && jpeg[at] == 0xFF)
        {
            var mark = jpeg[at + 1];
            var next = at + 2 + BinaryPrimitives.ReadUInt16BigEndian(jpeg.AsSpan(at + 2));
            if (next > jpeg.Length)
            {
                return null;
            }

            // Application segments but JFIF's and Adobe's (which say how to
            // read the pixels), and comments.
            if (mark is not (>= 0xE1 and <= 0xED or 0xEF or 0xFE))
            {
                result.Write(jpeg, at, next - at);
            }

            at = next;
            if (mark != 0xDA)
            {
                continue;
            }

            // The compressed data, to the next marker that is not part of it.
            var end = at;
            while (end + 1 < jpeg.Length && (jpeg[end] != 0xFF || jpeg[end + 1] is 0x00 or (>= 0xD0 and <= 0xD7)))
            {
                end++;
            }

            result.Write(jpeg, at, end - at);
            at = end;
            if (at + 1 < jpeg.Length && jpeg[at + 1] == 0xD9)
            {
                result.Write(jpeg, at, 2);
                return result.ToArray();
            }
        }

        return null;
    }
}
