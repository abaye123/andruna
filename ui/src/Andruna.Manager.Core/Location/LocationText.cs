using System.Globalization;
using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Sysd;

namespace Andruna.Manager.Core.Location;

/// <summary>How the manager words locations (ADR 0136).</summary>
public static class LocationText
{
    /// <summary>"800 m", "2.5 km", "12 km".</summary>
    public static string Distance(uint meters, IStrings strings)
    {
        if (meters < 1000)
        {
            return strings.Format("LocationMeters", meters.ToString(CultureInfo.CurrentCulture));
        }

        var km = meters / 1000.0;
        var text = km < 10 ? km.ToString("0.#", CultureInfo.CurrentCulture) : Math.Round(km).ToString("0", CultureInfo.CurrentCulture);
        return strings.Format("LocationKilometers", text);
    }

    /// <summary>"Haifa, Israel, within about 6.6 km".</summary>
    public static string Describe(ManualLocation l, IStrings strings) =>
        strings.Format("LocationPickerAccuracy", l.Label, Distance(l.AccuracyM, strings));

    /// <summary>
    /// Which chosen places reach the app (ADR 0145): microG asks sysd in its
    /// own name, so a place for the app alone does not reach what microG
    /// gets for it, and one for all apps reaches microG only when it starts,
    /// or not at all when a satellite receiver gives it the real position.
    /// Says no more than what sysd saw of the app.
    /// </summary>
    public static string Reach(string app, LocationSettings? s, IStrings strings)
    {
        var uses = s?.Uses ?? LocationUses.None;
        if (!uses.HasFlag(LocationUses.Microg))
        {
            return strings.Get("LocationReachUnknown");
        }

        return strings.Format(uses.HasFlag(LocationUses.Direct) ? "LocationReachBoth" : "LocationReachMicrog", app)
            + " " + strings.Get(s!.Gnss ? "LocationReachAllSatellite" : "LocationReachAll");
    }

    /// <summary>Whether the picker starts with "only this app" chosen: not when that does not reach all the app gets.</summary>
    public static bool StartsWithThisApp(LocationSettings? s) => s?.Uses.HasFlag(LocationUses.Microg) != true;

    /// <summary>What Windows can tell, as the app page says it.</summary>
    public static string State(WindowsLocation w, IStrings strings) => strings.Get(w switch
    {
        WindowsLocation.Available => "LocationStateAvailable",
        WindowsLocation.Rough => "LocationStateRough",
        WindowsLocation.NoPosition => "LocationStateNoPosition",
        WindowsLocation.Off => "LocationStateOff",
        _ => "LocationStateUnknown",
    });

    /// <summary>The label of a point picked on the map: its coordinates, five decimals.</summary>
    public static string MapPoint(double latitude, double longitude, IStrings strings) =>
        strings.Format(
            "LocationPickerMapPoint",
            latitude.ToString("0.00000", CultureInfo.InvariantCulture),
            longitude.ToString("0.00000", CultureInfo.InvariantCulture));
}
