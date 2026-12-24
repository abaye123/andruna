using Andruna.Manager.Core.Diagnostics;
using Xunit;

namespace Andruna.Manager.Tests;

/// <summary>Where the PC is does not go into a public report.</summary>
public class RedactedPositionTests
{
    private static readonly RedactionContext Nobody = new(string.Empty, string.Empty, []);

    [Theory]
    [InlineData("PlaceLabel: position 32.08 34.78, looking up", "PlaceLabel: position <position>, looking up")]
    [InlineData("Location[gps 32.080000,34.780000 hAcc=12.5 et=+1h]", "Location[gps <position> hAcc=12.5 et=+1h]")]
    [InlineData("geo:32.08,34.78?z=15", "geo:<position>?z=15")]
    [InlineData("GET /maps?ll=32.08%2C34.78&z=9", "GET /maps?ll=<position>&z=9")]
    [InlineData("at 32.08001, -34.78123 now", "at <position> now")]
    [InlineData("{\"lat\":32.08,\"lng\":34.78}", "{\"lat\":<position>,\"lng\":<position>}")]
    [InlineData("{\\\"latitude\\\": \\\"32.08\\\"}", "{\\\"latitude\\\": \\\"<position>\\\"}")]
    [InlineData("mLatitude=32.0800012 mLongitude=-34.78", "mLatitude=<position> mLongitude=<position>")]
    [InlineData("latitudeE7=320800012 longitude_e7: 347800012", "latitudeE7=<position> longitude_e7: <position>")]
    [InlineData("latLng: lat/lng: (32.0801,34.7801)", "latLng: lat/lng: (<position>)")]
    public void A_position_is_hidden(string text, string want) =>
        Assert.Equal(want, Redactor.Redact(text, Nobody));

    [Theory]
    [InlineData("frame took 16.6667 ms, 60.0024 fps")]
    [InlineData("latency=12.5 flat=1.25 platform: 14.1")]
    [InlineData("scale 0.12345, 0.98765")]
    [InlineData("size 411.42859 x 829.71429")]
    [InlineData("touch at 206.5,1273.25")]
    [InlineData("version 12.0.7, 5.10.3")]
    [InlineData("list position 5, 12 items")]
    [InlineData("java.lang.String.valueOf(String.java:41)")]
    [InlineData("translation: 1234.56789, 987.65432")]
    public void Other_numbers_stay(string text) =>
        Assert.Equal(text, Redactor.Redact(text, Nobody));
}
