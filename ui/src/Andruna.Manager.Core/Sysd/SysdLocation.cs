namespace Andruna.Manager.Core.Sysd;

/// <summary>What Windows can tell about the PC's position (ADR 0136); unknown values pass through.</summary>
public enum WindowsLocation : byte
{
    /// <summary>Not known (not a location dialog, or not checked).</summary>
    Unknown = 0,

    /// <summary>Windows reported a position.</summary>
    Available = 1,

    /// <summary>Location is on, but Windows found no position (no sensor, no Wi-Fi positioning).</summary>
    NoPosition = 2,

    /// <summary>Location is off in Windows' settings, or desktop apps may not use it.</summary>
    Off = 3,

    /// <summary>Windows has only a rough position (from the internet address).</summary>
    Rough = 4,
}

/// <summary>Helpers of <see cref="WindowsLocation"/>.</summary>
public static class WindowsLocationExtensions
{
    /// <summary>Whether the user should be offered to choose a location by hand.</summary>
    public static bool OffersManual(this WindowsLocation w) =>
        w is WindowsLocation.NoPosition or WindowsLocation.Off or WindowsLocation.Rough;
}

/// <summary>
/// A location the user chose by hand (a city, or a point on the map), served
/// to apps instead of Windows' position: latitude and longitude in units of
/// 1e-7 degrees, how far the real position may be from the point (meters),
/// and what the user chose, for display.
/// </summary>
public sealed record ManualLocation(int LatitudeE7, int LongitudeE7, uint AccuracyM, string Label)
{
    /// <summary>Largest accepted accuracy: half the Earth's circumference.</summary>
    public const uint MaxAccuracyM = 20_037_509;

    public double Latitude => LatitudeE7 / 1e7;

    public double Longitude => LongitudeE7 / 1e7;

    /// <summary>From degrees; null outside the valid range.</summary>
    public static ManualLocation? FromDegrees(double latitude, double longitude, uint accuracyM, string label)
    {
        if (!double.IsFinite(latitude) || !double.IsFinite(longitude))
        {
            return null;
        }

        var l = new ManualLocation((int)Math.Round(latitude * 1e7), (int)Math.Round(longitude * 1e7), accuracyM, label);
        return l.IsValid ? l : null;
    }

    /// <summary>Coordinates on the Earth, an accuracy between 1 m and <see cref="MaxAccuracyM"/>, a label of at most 200 bytes.</summary>
    public bool IsValid =>
        LatitudeE7 is >= -900_000_000 and <= 900_000_000 &&
        LongitudeE7 is >= -1_800_000_000 and <= 1_800_000_000 &&
        AccuracyM is >= 1 and <= MaxAccuracyM &&
        System.Text.Encoding.UTF8.GetByteCount(Label) <= 200;
}

/// <summary>
/// GetLocationSettings' answer (0x8040): what Windows can tell, whether it
/// reports a GNSS device, the locations chosen for the app and for all apps,
/// and how the app was seen to ask (none from an older sysd).
/// </summary>
public sealed record LocationSettings(
    WindowsLocation Windows, bool Gnss, ManualLocation? App, ManualLocation? All, LocationUses Uses = LocationUses.None);

/// <summary>The ways an app was seen to ask for its location; unknown bits pass through.</summary>
[Flags]
public enum LocationUses : byte
{
    /// <summary>It did not ask yet, as far as sysd saw.</summary>
    None = 0,

    /// <summary>It asked Andruna's location service itself.</summary>
    Direct = 1,

    /// <summary>microG got the location for it: a place chosen for the app alone does not reach that.</summary>
    Microg = 2,
}
