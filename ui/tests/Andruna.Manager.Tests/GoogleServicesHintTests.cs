using System.Runtime.CompilerServices;
using System.Text.Json;
using Andruna.Manager.Core.Dialogs;
using Andruna.Manager.Core.Events;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Tests;

/// <summary>
/// What the manager says about Google's own services installed as an app: in
/// the install dialog and in the window for an app that stopped, each through
/// a pipe to a scripted sysd.
/// </summary>
public class GoogleServicesHintTests
{
    private const string Gms = "com.google.android.gms";
    private const string Gsf = "com.google.android.gsf";
    private const string KeepsOut = "GoogleOwnMessage GoogleOwnKeepsMicroGOut";
    private static readonly string Another = string.Concat(Enumerable.Repeat("ab", 32));
    private static readonly KeyStrings Strings = new();

    /// <param name="installed">The version code sysd says is installed under the file's name.</param>
    /// <param name="usersApps">The user's apps (ListPackageInfo); microG as part of Andruna is not among them.</param>
    private static FakeSysd Sysd(string package, string signer, ulong installed, string[] usersApps, SysdResponse end, List<SysdRequest> seen) =>
        TestServices.PackageSysd([.. usersApps.Select(p => TestServices.Info(p))], (id, req) =>
        {
            lock (seen)
            {
                seen.Add(req);
            }

            return req.Kind switch
            {
                SysdWire.Kind.InspectPackage => TestWire.Encode(new SysdResponse.Details(new PackageDetails(
                    package, 7, "1.2", "Example", 21, 34, signer, 3, [], [], string.Empty, installed, string.Empty)), id),
                SysdWire.Kind.BeginInstall => TestWire.Encode(new SysdResponse.InstallBegun(42), id),
                SysdWire.Kind.WaitInstall => TestWire.Encode(end, id),
                _ => null,
            };
        });

    private static SysdResponse Done(string package) =>
        new SysdResponse.Installed(new InstallOutcome(package, 7, "1.2", false, CompileStatus.Compiled, string.Empty, 1));

    private static InstallViewModel Vm(FakeSysd sysd, params string[] files) =>
        new(files, new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings, "en-US") { WaitMs = 50 };

    [Fact]
    public async Task GooglesOwn_IsExplained_AndStillInstalledWhenTheUserInsists()
    {
        var seen = new List<SysdRequest>();
        await using var sysd = Sysd(Gms, Another, 0, [], Done(Gms), seen);
        var vm = Vm(sysd, @"C:\Downloads\gms.apk");

        await vm.InspectAsync();

        Assert.Equal((InstallStage.Confirm, true), (vm.Stage, vm.CanInstall));
        Assert.Equal((KeepsOut, true), (vm.GoogleHint, vm.HasGoogleHint));

        await vm.InstallAsync();

        // Installed as any app, and the hint is still there to act on.
        Assert.Equal(InstallStage.Done, vm.Stage);
        Assert.Equal(KeepsOut, vm.GoogleHint);
        Assert.Single(seen, r => r.Kind == SysdWire.Kind.BeginInstall);
    }

    [Theory]
    // microG itself, new and as an update, however the digest is written.
    [InlineData(Gms, GoogleServicesHint.MicroGSigner, 0, null)]
    [InlineData(Gms, GoogleServicesHint.MicroGSigner, 5, null)]
    [InlineData(Gms, "9BD06727E62796C0130EB6DAB39B73157451582CBD138E86C468ACC395D14165", 0, null)]
    // Another app, also one whose name only starts so.
    [InlineData("com.example.app", null, 0, null)]
    [InlineData("com.google.android.gms.example", null, 0, null)]
    // Google Services Framework does not keep microG out.
    [InlineData(Gsf, null, 0, "GoogleOwnMessage")]
    public async Task TheFile_IsKnownByNameAndSigner(string package, string? signer, ulong installed, string? expected)
    {
        await using var sysd = Sysd(package, signer ?? Another, installed, [], Done(package), []);
        var vm = Vm(sysd, @"C:\Downloads\app.apk");

        await vm.InspectAsync();

        Assert.Equal(InstallStage.Confirm, vm.Stage);
        Assert.Equal(expected, vm.GoogleHint);
        Assert.Equal(expected is not null, vm.HasGoogleHint);
    }

    [Fact]
    public async Task SeveralFilesOfOneInstall_GetOneHint()
    {
        var seen = new List<SysdRequest>();
        await using var sysd = Sysd(Gms, Another, 0, [], Done(Gms), seen);
        string[] files = [@"C:\Downloads\base.apk", @"C:\Downloads\split_config.x86_64.apk", @"C:\Downloads\split_config.he.apk"];
        var vm = Vm(sysd, files);

        await vm.InspectAsync();

        Assert.Equal(KeepsOut, vm.GoogleHint);
        Assert.Equal(files, Assert.Single(seen, r => r.Kind == SysdWire.Kind.InspectPackage).Paths!);
    }

    [Fact]
    public async Task WithMicroGInstalled_TheHintSaysTheFileCannotReplaceIt()
    {
        var refused = new SysdResponse.Error(SysdErrorCode.SignerMismatch, "signed by another key");
        await using var sysd = Sysd(Gms, Another, 5, ["org.example.app"], refused, []);
        var vm = Vm(sysd, @"C:\Downloads\gms.apk");

        await vm.InspectAsync();

        Assert.Equal("GoogleOwnMessage GoogleOwnMicroGInstalled", vm.GoogleHint);
        Assert.True(vm.CanInstall);

        // sysd decides, as before; the hint stays beside its refusal.
        await vm.InstallAsync();
        Assert.Equal((InstallStage.Failed, "SysdErrorSignerMismatch"), (vm.Stage, vm.Problem?.Message));
        Assert.True(vm.HasGoogleHint);
    }

    [Fact]
    public async Task AnUpdateOfGooglesOwn_IsNotTakenForMicroG()
    {
        await using var sysd = Sysd(Gms, Another, 5, [Gms], Done(Gms), []);
        var vm = Vm(sysd, @"C:\Downloads\gms.apk");

        await vm.InspectAsync();

        Assert.Equal(KeepsOut, vm.GoogleHint);
    }

    [Theory]
    [InlineData(Gms, KeepsOut, Gms, "org.example.app")]
    [InlineData(Gsf, "GoogleOwnMessage", Gsf)]
    // microG stopped: it is part of Andruna, not one of the user's apps.
    [InlineData(Gms, null, "org.example.app")]
    [InlineData("org.example.app", null, "org.example.app", Gms)]
    public async Task AnAppThatStopped_GetsTheHint_OnlyWhenItIsGooglesOwn(string stopped, string? expected, params string[] usersApps)
    {
        var polls = 0;
        await using var sysd = TestServices.PackageSysd([.. usersApps.Select(p => TestServices.Info(p))], (id, req) =>
        {
            if (req.Kind != SysdWire.Kind.WaitDialog)
            {
                return null;
            }

            if (Interlocked.Increment(ref polls) == 1)
            {
                return TestWire.Encode(new SysdResponse.Dialogs(new DialogBatch([], new SysdDialog(
                    11, stopped, "Example", string.Empty, new DialogBody.Crash(77, 1, "java.lang.SecurityException")))), id);
            }

            Thread.Sleep(20);
            return TestWire.Encode(new SysdResponse.Dialogs(new DialogBatch([], null)), id);
        });
        using var waiter = sysd.Client();
        using var reporter = sysd.Client();
        var shown = new RecordingDialogs();
        var pump = new DialogPump(waiter, reporter, shown, Strings, "he-IL", TimeSpan.FromMilliseconds(10), waitMs: 50, packages: reporter);
        using var cts = new CancellationTokenSource();
        var run = pump.RunAsync(() => true, cts.Token);

        var deadline = DateTime.UtcNow + TimeSpan.FromSeconds(10);
        while (Volatile.Read(ref polls) < 2)
        {
            Assert.True(DateTime.UtcNow < deadline, "timed out");
            await Task.Delay(10);
        }

        cts.Cancel();
        Assert.Equal(EventPumpEnd.Cancelled, await run);
        var report = Assert.Single(shown.Crashes).Report;
        Assert.Equal(expected, report.GoogleHint);
        Assert.Equal("CrashReasonApp:java.lang.SecurityException", report.Explanation);
    }

    [Fact]
    public void MicroGsSigner_IsThePinned()
    {
        using var pin = JsonDocument.Parse(File.ReadAllText(Path.Combine(Repository(), "microg.json")));

        Assert.Equal(GoogleServicesHint.MicroGSigner, pin.RootElement.GetProperty("signer").GetString());
    }

    private static string Repository([CallerFilePath] string here = "") =>
        Path.GetFullPath(Path.Combine(Path.GetDirectoryName(here)!, "..", "..", ".."));
}
