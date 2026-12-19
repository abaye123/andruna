using System.Runtime.CompilerServices;
using Andruna.Manager.Core.Dialogs;
using Andruna.Manager.Core.Location;
using Andruna.Manager.Core.Platform;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Tests;

/// <summary>Choosing a location by hand (ADR 0136): the city list, the words, the dialog's note and its report to sysd.</summary>
public class LocationTests
{
    private static readonly KeyStrings Strings = new();

    private static string PlacesFile([CallerFilePath] string here = "") => Path.GetFullPath(Path.Combine(
        Path.GetDirectoryName(here)!, "..", "..", "src", "Andruna.Manager", "Assets", "places.tsv"));

    private static readonly Lazy<PlaceIndex> Shipped = new(() => PlaceIndex.Load(PlacesFile()));

    [Fact]
    public void TheShippedList_ReadsWhole_AndFindsCitiesInEnglishAndHebrew()
    {
        Assert.True(Shipped.Value.Count > 7000, $"{Shipped.Value.Count} places");
        var haifa = Shipped.Value.Search("haifa")[0];
        Assert.Equal(("Haifa", "חיפה", "Israel", "ישראל"), (haifa.Name, haifa.NameHe, haifa.Country, haifa.CountryHe));
        Assert.Equal(haifa, Shipped.Value.Search("חיפה")[0]);
        Assert.Equal("חיפה, ישראל", haifa.Label(hebrew: true));
        Assert.Equal("Haifa, Israel", haifa.Label(hebrew: false));
        var l = haifa.ToLocation(hebrew: false);
        Assert.True(l.IsValid);
        Assert.InRange(l.Latitude, 32.7, 32.9);
        Assert.InRange(l.AccuracyM, 1000u, 20_000u);

        // Larger cities first; a country after a comma narrows.
        Assert.Equal("United Kingdom", Shipped.Value.Search("London")[0].Country);
        Assert.All(Shipped.Value.Search("London, Canada"), p => Assert.Equal("Canada", p.Country));
        Assert.Equal("Paris", Shipped.Value.Search("paris")[0].Name);
    }

    [Fact]
    public void Search_RanksStartsThenWordsThenContains_AndIgnoresDiacritics()
    {
        var index = PlaceIndex.Parse([
            "# comment",
            "Sao Vicente\t\tCabo Verde\t\t\t16.9\t-25.0\t2000\t80000",
            "São Paulo\tסאו פאולו\tBrazil\tברזיל\tSão Paulo\t-23.55\t-46.63\t40000\t20000000",
            "Vila Paulo\t\tBrazil\t\t\t-10\t-40\t1000\t100",
            "Napaulopolis\t\tNowhere\t\t\t1\t1\t1000\t10",
            "broken line",
        ]);
        Assert.Equal(4, index.Count);
        Assert.Equal(["São Paulo", "Vila Paulo", "Napaulopolis"], index.Search("paulo").Select(p => p.Name));
        Assert.Equal(["São Paulo"], index.Search("sao p").Select(p => p.Name));
        Assert.Equal(["São Paulo"], index.Search("סאו").Select(p => p.Name));
        Assert.Empty(index.Search("   "));
        Assert.Equal("sao paulo", PlaceIndex.Normalize("  São   PAULO "));
    }

    [Fact]
    public void ManualLocations_AreChecked()
    {
        Assert.Null(ManualLocation.FromDegrees(91, 0, 10, string.Empty));
        Assert.Null(ManualLocation.FromDegrees(0, 0, 0, string.Empty));
        Assert.Null(ManualLocation.FromDegrees(double.NaN, 0, 10, string.Empty));
        Assert.Null(ManualLocation.FromDegrees(0, 0, 10, new string('x', 201)));
        var l = ManualLocation.FromDegrees(-33.86, 151.21, 5000, "Sydney")!;
        Assert.Equal((-338_600_000, 1_512_100_000), (l.LatitudeE7, l.LongitudeE7));
    }

    [Fact]
    public void Words()
    {
        Assert.Equal("LocationMeters:800", LocationText.Distance(800, Strings));
        Assert.Equal("LocationKilometers:12", LocationText.Distance(12_400, Strings));
        var l = new ManualLocation(0, 0, 2500, "X");
        Assert.StartsWith("LocationPickerAccuracy:X|LocationKilometers:2", LocationText.Describe(l, Strings));
        Assert.Equal("LocationStateOff", LocationText.State(WindowsLocation.Off, Strings));
        Assert.Equal("LocationStateUnknown", LocationText.State((WindowsLocation)9, Strings));
        Assert.Equal("LocationPickerMapPoint:32.10000|-0.50000", LocationText.MapPoint(32.1, -0.5, Strings));
    }

    /// <summary>The text says only what sysd saw, and the picker starts with "this app" only when nothing speaks against it.</summary>
    [Theory]
    [InlineData(LocationUses.None, false, "LocationReachUnknown", true)]
    [InlineData(LocationUses.Direct, true, "LocationReachUnknown", true)]
    [InlineData(LocationUses.Microg, false, "LocationReachMicrog:Maps LocationReachAll", false)]
    [InlineData(LocationUses.Microg, true, "LocationReachMicrog:Maps LocationReachAllSatellite", false)]
    [InlineData(LocationUses.Direct | LocationUses.Microg, false, "LocationReachBoth:Maps LocationReachAll", false)]
    public void WhichPlacesReachTheApp(LocationUses uses, bool gnss, string text, bool thisApp)
    {
        var s = new LocationSettings(WindowsLocation.Available, gnss, null, null, uses);
        Assert.Equal(text, LocationText.Reach("Maps", s, Strings));
        Assert.Equal(thisApp, LocationText.StartsWithThisApp(s));
    }

    [Fact]
    public void WithoutAnAnswer_TheTextIsTheOneForAnyApp()
    {
        Assert.Equal("LocationReachUnknown", LocationText.Reach("Maps", null, Strings));
        Assert.True(LocationText.StartsWithThisApp(null));
    }

    /// <summary>An older sysd's answer ends after the two places.</summary>
    [Fact]
    public void AnOlderSysdsAnswer_SaysNothingOfTheUse()
    {
        var old = new SysdResponse.Location(new LocationSettings(WindowsLocation.Off, true, null, null, LocationUses.Microg));
        var bytes = TestWire.Encode(old, 7);
        var (_, now) = SysdWire.DecodeResponse(bytes);
        Assert.Equal(LocationUses.Microg, Assert.IsType<SysdResponse.Location>(now).Value.Uses);
        var (_, before) = SysdWire.DecodeResponse(bytes[..^1]);
        Assert.Equal(LocationUses.None, Assert.IsType<SysdResponse.Location>(before).Value.Uses);
    }

    /// <summary>The app page, from sysd's answer over the pipe to its text.</summary>
    [Fact]
    public async Task TheAppPage_SaysThatAPlaceForTheAppDoesNotReachIt()
    {
        var uses = LocationUses.None;
        await using var sysd = new FakeSysd((id, req) => req.Kind == SysdWire.Kind.GetLocationSettings
            ? TestWire.Encode(new SysdResponse.Location(new LocationSettings(WindowsLocation.Available, false, null, null, uses)), id)
            : FakeSysd.Answer(id, req, []));
        var dir = Path.Combine(Path.GetTempPath(), "andruna-location-" + Guid.NewGuid().ToString("N"));
        var vm = new AppPageViewModel("com.example.maps", new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings, TestServices.AppPage(new AndrunaPaths(dir)));
        Assert.Equal("LocationReachUnknown", vm.LocationReachText);
        await vm.ReadLocationAsync();
        Assert.Equal("LocationReachUnknown", vm.LocationReachText);

        // The app used its location meanwhile: the picker asks again.
        uses = LocationUses.Microg;
        var changed = new List<string?>();
        vm.PropertyChanged += (_, e) => changed.Add(e.PropertyName);
        Assert.Equal(LocationUses.Microg, (await vm.ReadLocationAsync())!.Uses);
        Assert.Equal($"LocationReachMicrog:{vm.Title} LocationReachAll", vm.LocationReachText);
        Assert.Contains(nameof(AppPageViewModel.LocationReachText), changed);
    }

    private static SysdDialog Location(WindowsLocation w) => new(
        1, "com.example.maps", "Maps", string.Empty,
        new DialogBody.Permission("android.permission-group.LOCATION", ["android.permission.ACCESS_FINE_LOCATION"], true, w));

    [Theory]
    [InlineData(WindowsLocation.NoPosition, "PermissionLocationNoSensor")]
    [InlineData(WindowsLocation.Off, "PermissionLocationOff")]
    [InlineData(WindowsLocation.Rough, "PermissionLocationRough")]
    [InlineData(WindowsLocation.Available, "")]
    [InlineData(WindowsLocation.Unknown, "")]
    public void TheLocationDialog_SaysWhenWindowsHasNoPosition(WindowsLocation w, string note)
    {
        var p = PermissionPrompt.For(Location(w), Strings);
        Assert.Equal(note, p.LocationNote);
        Assert.Equal(note.Length > 0, p.OffersManualLocation);
        Assert.Equal(note.Length > 0, w.OffersManual());
        Assert.Equal("PermissionAskLocation:⁨Maps⁩", p.Question);
    }

    [Fact]
    public void OtherGroups_HaveNoLocationNote()
    {
        var d = new SysdDialog(1, "a.b", "A", string.Empty, new DialogBody.Permission(
            "android.permission-group.CAMERA", ["android.permission.CAMERA"], true, WindowsLocation.Off));
        Assert.False(PermissionPrompt.For(d, Strings).OffersManualLocation);
    }

    /// <summary>Windows' contacts turned off are told, without the choice of a location (ADR 0231).</summary>
    [Theory]
    [InlineData(WindowsLocation.Off, "PermissionContactsOff")]
    [InlineData(WindowsLocation.Unknown, "")]
    public void TheContactsDialog_SaysWhenWindowsGivesNone(WindowsLocation w, string note)
    {
        var d = new SysdDialog(1, "a.b", "A", string.Empty, new DialogBody.Permission(
            "android.permission-group.CONTACTS", ["android.permission.READ_CONTACTS"], false, w));
        var p = PermissionPrompt.For(d, Strings);
        Assert.Equal(note, p.WindowsNote);
        Assert.False(p.OffersManualLocation);
        Assert.Equal("PermissionAskContacts:\u2068A\u2069", p.Question);
        Assert.Equal([DialogChoice.Allow, DialogChoice.Deny], p.Buttons.Select(b => b.Choice));
    }

    /// <summary>The location chosen in the dialog reaches sysd before the dialog's answer.</summary>
    [Fact]
    public async Task TheChosenLocation_IsSentBeforeTheAnswer()
    {
        var reports = new List<SysdRequest>();
        var polls = 0;
        await using var sysd = new FakeSysd((id, req) =>
        {
            switch (req.Kind)
            {
                case SysdWire.Kind.WaitDialog:
                    var batch = Interlocked.Increment(ref polls) == 1
                        ? new DialogBatch([], Location(WindowsLocation.NoPosition))
                        : new DialogBatch([], null);
                    Thread.Sleep(polls > 1 ? 20 : 0);
                    return TestWire.Encode(new SysdResponse.Dialogs(batch), id);
                case SysdWire.Kind.SetManualLocation:
                    lock (reports)
                    {
                        reports.Add(req);
                    }

                    return TestWire.Encode(new SysdResponse.ManualLocationSet(), id);
                case SysdWire.Kind.FinishDialog:
                    lock (reports)
                    {
                        reports.Add(req);
                    }

                    return TestWire.Encode(new SysdResponse.DialogFinished(), id);
                case SysdWire.Kind.DialogShown:
                    return TestWire.Encode(new SysdResponse.DialogShownNoted(), id);
                default:
                    return FakeSysd.Answer(id, req, []);
            }
        });
        using var waiter = sysd.Client();
        using var reporter = sysd.Client();
        var shown = new RecordingDialogs();
        var pump = new DialogPump(waiter, reporter, shown, Strings, "en-US", TimeSpan.FromMilliseconds(10), waitMs: 50);
        using var cts = new CancellationTokenSource();
        var run = pump.RunAsync(() => true, cts.Token);
        var start = DateTime.UtcNow;
        while (shown.Permissions.Count == 0)
        {
            Assert.True(DateTime.UtcNow - start < TimeSpan.FromSeconds(10));
            await Task.Delay(10);
        }

        var (session, prompt) = shown.Permissions[0];
        Assert.True(prompt.OffersManualLocation);
        var haifa = new ManualLocation(327_940_000, 349_896_000, 6_600, "Haifa, Israel");
        session.SetManualLocation(allApps: false, haifa);
        session.Finish(DialogChoice.AllowOnce);
        session.SetManualLocation(allApps: true, haifa);
        await pump.ReportsDone;
        cts.Cancel();
        await run;

        Assert.Equal(2, reports.Count);
        Assert.Equal((SysdWire.Kind.SetManualLocation, "com.example.maps", haifa), (reports[0].Kind, reports[0].Package, reports[0].Location));
        Assert.Equal((SysdWire.Kind.FinishDialog, DialogChoice.AllowOnce), (reports[1].Kind, reports[1].Choice));
    }
}
