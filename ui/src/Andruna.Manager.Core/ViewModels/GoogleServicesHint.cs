using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Sysd;

namespace Andruna.Manager.Core.ViewModels;

/// <summary>
/// What the user is told about Google's own services installed as an app
/// (docs/spec/07-google-services.md): on a phone they are part of the system
/// and hold permissions no installed app gets, so they cannot work here, and
/// microG stands in for them. Only words: nothing is refused or replaced,
/// and the install goes on as for any app.
/// </summary>
public static class GoogleServicesHint
{
    /// <summary>
    /// The SHA-256 of microG's signing certificate, as <c>microg.json</c>
    /// pins it (a test compares the two).
    /// </summary>
    public const string MicroGSigner = "9bd06727e62796c0130eb6dab39b73157451582cbd138e86c468acc395d14165";

    /// <summary>Google Services Framework, the other part of Google's own services.</summary>
    public const string FrameworkPackage = "com.google.android.gsf";

    /// <summary>
    /// The package has the name of one of Google's own services. It may still
    /// be microG, which takes the first name.
    /// </summary>
    public static bool HasGooglesName(string package) => package is GoogleViewModel.MicroGPackage or FrameworkPackage;

    /// <summary>
    /// Google's own services: their name, and not signed by microG. Google's
    /// certificate is not compared; a third build under these names could not
    /// work as an app either.
    /// </summary>
    public static bool IsGooglesOwn(string package, string signerSha256) =>
        HasGooglesName(package) && !string.Equals(signerSha256, MicroGSigner, StringComparison.OrdinalIgnoreCase);

    /// <summary>The hint for package files about to be installed, or null when they are not Google's own services.</summary>
    public static async Task<string?> ForInstallAsync(PackageDetails d, ISysdClient sysd, IStrings strings, CancellationToken ct = default)
    {
        if (!IsGooglesOwn(d.Package, d.SignerSha256))
        {
            return null;
        }

        // Installed, but not one of the user's apps: Andruna's own microG,
        // which a file of another signer cannot replace.
        var microGInstalled = d is { Package: GoogleViewModel.MicroGPackage, InstalledVersionCode: > 0 }
            && await IsUsersAppAsync(d.Package, sysd, ct) == false;
        return microGInstalled
            ? strings.Get("GoogleOwnMessage") + " " + strings.Get("GoogleOwnMicroGInstalled")
            : Text(d.Package, strings);
    }

    /// <summary>
    /// The hint for an app that stopped, or null. The dialog does not name the
    /// signer: microG is part of Andruna and not one of the user's apps, so a
    /// package of these names among them is another build.
    /// </summary>
    public static async Task<string?> ForStoppedAppAsync(string package, ISysdClient sysd, IStrings strings, CancellationToken ct = default) =>
        HasGooglesName(package) && await IsUsersAppAsync(package, sysd, ct) == true ? Text(package, strings) : null;

    // Only the first name is microG's, so only that package keeps microG out.
    private static string Text(string package, IStrings strings) => package == GoogleViewModel.MicroGPackage
        ? strings.Get("GoogleOwnMessage") + " " + strings.Get("GoogleOwnKeepsMicroGOut")
        : strings.Get("GoogleOwnMessage");

    /// <summary>Whether the package is among the user's apps, or null when sysd does not say.</summary>
    private static async Task<bool?> IsUsersAppAsync(string package, ISysdClient sysd, CancellationToken ct)
    {
        var r = await sysd.ListPackageInfoAsync(string.Empty, ct);
        return r.IsOk ? r.Value!.Any(p => p.Package == package) : null;
    }
}
