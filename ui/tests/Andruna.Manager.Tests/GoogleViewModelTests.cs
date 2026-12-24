using System.Runtime.CompilerServices;
using System.Xml.Linq;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Tests;

/// <summary>
/// The Google page against a test sysd that answers the Google account
/// requests over the real pipe protocol (ADR 0181).
/// </summary>
public class GoogleViewModelTests
{
    private sealed class Page : IAsyncDisposable
    {
        private readonly CancellationTokenSource _stop = new();
        private readonly SysdClient _commands;
        private readonly SysdClient _watchClient;
        private readonly Task _watch;
        private readonly FakeGoogleAccount? _google;

        public Page(FakeSysd sysd, FakeGoogleAccount? google = null, RecordingLauncher? launcher = null)
        {
            _google = google;
            _commands = sysd.Client();
            _watchClient = sysd.Client();
            Launcher = launcher ?? new RecordingLauncher();
            Vm = new GoogleViewModel(_commands, _watchClient, new KeyStrings(), Launcher, packages: _commands);
            _watch = Vm.WatchAsync(_stop.Token);
        }

        public GoogleViewModel Vm { get; }

        public RecordingLauncher Launcher { get; }

        public Task Watch => _watch;

        public async ValueTask DisposeAsync()
        {
            // The test sysd's waits end, so it can stop at once.
            _google?.Dispose();
            _stop.Cancel();
            await _watch;
            _commands.Dispose();
            _watchClient.Dispose();
        }
    }

    private static FakeSysd Sysd(FakeGoogleAccount google) =>
        new((id, req) => google.Answer(id, req) ?? FakeSysd.Answer(id, req, []));

    private static async Task Until(Func<bool> condition, string what)
    {
        var deadline = DateTime.UtcNow + TimeSpan.FromSeconds(15);
        while (!condition())
        {
            Assert.True(DateTime.UtcNow < deadline, $"timed out waiting for: {what}");
            await Task.Delay(20);
        }
    }

    private static PackageInfo Info(string package) => new(package, package, 1, "1", "", "", [], 0, 0, "");

    [Theory]
    [InlineData(null, "org.example.app")]
    [InlineData("com.google.android.gms", "org.example.app", "com.android.vending", "com.google.android.gms")]
    [InlineData("com.android.vending", "com.android.vending")]
    public async Task AnotherCopyOfGooglesServices_IsNamed(string? expected, params string[] installed)
    {
        using var google = new FakeGoogleAccount();
        await using var sysd = new FakeSysd((id, req) => google.Answer(id, req)
            ?? (req.Kind == SysdWire.Kind.ListPackageInfo
                ? TestWire.Encode(new SysdResponse.PackageInfos(installed.Select(Info).ToList()), id)
                : FakeSysd.Answer(id, req, [])));
        await using var page = new Page(sysd, google);

        await Until(() => page.Vm.IsLoaded, "the first state");

        Assert.Equal(expected, page.Vm.OtherServicesPackage);
        Assert.Equal(expected is not null, page.Vm.HasOtherServices);
    }

    [Fact]
    public async Task ByDefault_MicroGRuns_WithoutAnAccount_AndSignInOffered()
    {
        using var google = new FakeGoogleAccount();
        await using var sysd = Sysd(google);
        await using var page = new Page(sysd, google);

        await Until(() => page.Vm.IsLoaded, "the first state");

        Assert.Equal(GoogleTier.MicroG, page.Vm.Tier);
        Assert.True(page.Vm.IsMicroG);
        Assert.False(page.Vm.IsNone);
        Assert.True(page.Vm.CanChooseTier);
        Assert.Equal("GoogleTierMicroGTitle", page.Vm.TierTitle);
        Assert.Equal("GoogleTierMicroGDescription", page.Vm.TierDescription);
        Assert.False(page.Vm.IsSignedIn);
        Assert.True(page.Vm.ShowSignIn);
        Assert.True(page.Vm.CanSignIn);
        Assert.False(page.Vm.ShowAccount);
        Assert.False(page.Vm.HasProblem);
    }

    [Fact]
    public async Task TheUserTurnsMicroGOff_AndOnAgain()
    {
        using var google = new FakeGoogleAccount();
        await using var sysd = Sysd(google);
        await using var page = new Page(sysd, google);
        await Until(() => page.Vm.IsLoaded, "the first state");

        await page.Vm.SetTierAsync(GoogleTier.None);

        Assert.Equal(GoogleTier.None, google.State.Tier);
        Assert.True(page.Vm.IsNone);
        Assert.Equal("GoogleTierNoneTitle", page.Vm.TierTitle);
        Assert.Equal("GoogleTierNoneDescription", page.Vm.TierDescription);
        // Signing in stays offered: it turns microG on.
        Assert.True(page.Vm.CanSignIn);

        await page.Vm.SetTierAsync(GoogleTier.MicroG);

        Assert.Equal(GoogleTier.MicroG, google.State.Tier);
        Assert.True(page.Vm.IsMicroG);
        Assert.False(page.Vm.HasProblem);
    }

    [Fact]
    public async Task SignIn_WhileMicroGIsOff_TurnsItOn()
    {
        using var google = new FakeGoogleAccount(FakeGoogleAccount.Off());
        await using var sysd = Sysd(google);
        await using var page = new Page(sysd, google);
        await Until(() => page.Vm.IsLoaded, "the first state");
        Assert.True(page.Vm.IsNone);

        await page.Vm.SignInAsync();
        google.FinishSignIn("user@example.org");

        await Until(() => page.Vm.IsSignedIn, "the account");
        Assert.True(page.Vm.IsMicroG);
    }

    [Fact]
    public async Task SignIn_ThenTheUserFinishes_ShowsMicroGAndTheAccount()
    {
        using var google = new FakeGoogleAccount(FakeGoogleAccount.Off());
        await using var sysd = Sysd(google);
        await using var page = new Page(sysd, google);
        await Until(() => page.Vm.IsLoaded, "the first state");

        await page.Vm.SignInAsync();

        Assert.True(page.Vm.IsSigningIn);
        Assert.False(page.Vm.ShowSignIn);
        Assert.True(page.Vm.CanCancelSignIn);
        Assert.Equal(GoogleSignInState.Running, google.State.SignIn);

        // The user signs in on Google's page; the page learns it through the long poll.
        google.FinishSignIn("user@example.org");
        await Until(() => page.Vm.IsMicroG, "microG after the sign-in");

        Assert.Equal("GoogleTierMicroGTitle", page.Vm.TierTitle);
        Assert.Equal("GoogleTierMicroGDescription", page.Vm.TierDescription);
        Assert.Equal("user@example.org", page.Vm.Email);
        Assert.Equal("GoogleSignedInAsFormat:user@example.org", page.Vm.AccountText);
        Assert.True(page.Vm.ShowAccount);
        Assert.True(page.Vm.CanSignOut);
        Assert.False(page.Vm.IsSigningIn);
        Assert.False(page.Vm.HasProblem);
        Assert.False(page.Vm.HasNotice);
    }

    [Fact]
    public async Task Cancel_EndsTheSignIn_AndSaysSo()
    {
        using var google = new FakeGoogleAccount();
        await using var sysd = Sysd(google);
        await using var page = new Page(sysd, google);
        await Until(() => page.Vm.IsLoaded, "the first state");

        await page.Vm.SignInAsync();
        await page.Vm.CancelSignInAsync();

        Assert.Equal(GoogleSignInOutcome.Cancelled, google.State.Outcome);
        Assert.False(page.Vm.IsSigningIn);
        Assert.True(page.Vm.ShowSignIn);
        Assert.Equal("GoogleSignInCancelled", page.Vm.Notice);
        Assert.Equal(GoogleTier.MicroG, page.Vm.Tier);
    }

    [Fact]
    public async Task Unavailable_SaysWhy_InSysdsWords()
    {
        using var google = new FakeGoogleAccount { UnavailableReason = "microG is not installed" };
        await using var sysd = Sysd(google);
        await using var page = new Page(sysd, google);
        await Until(() => page.Vm.IsLoaded, "the first state");

        await page.Vm.SignInAsync();

        Assert.Equal("GoogleSignInUnavailableTitle", page.Vm.ProblemTitle);
        Assert.Equal("GoogleReasonFormat:GoogleSignInUnavailableMessage|microG is not installed", page.Vm.ProblemMessage);
        Assert.True(page.Vm.ShowSignIn);
        Assert.Equal(GoogleTier.MicroG, page.Vm.Tier);
    }

    [Fact]
    public async Task Failed_SaysTheSignInDidNotFinish()
    {
        using var google = new FakeGoogleAccount();
        await using var sysd = Sysd(google);
        await using var page = new Page(sysd, google);
        await Until(() => page.Vm.IsLoaded, "the first state");

        await page.Vm.SignInAsync();
        google.FailSignIn("the sign-in page could not be shown");
        await Until(() => page.Vm.HasProblem, "the failure");

        Assert.Equal("GoogleSignInFailedTitle", page.Vm.ProblemTitle);
        Assert.Contains("the sign-in page could not be shown", page.Vm.ProblemMessage);
        Assert.True(page.Vm.ShowSignIn);
    }

    [Theory]
    [InlineData(GoogleSignInOutcome.NoWebView, "GoogleSignInNoWebViewMessage")]
    [InlineData(GoogleSignInOutcome.NoAnswer, "GoogleSignInNoAnswerMessage")]
    [InlineData(GoogleSignInOutcome.PageNotLoaded, "GoogleSignInPageNotLoadedMessage")]
    [InlineData(GoogleSignInOutcome.PageNotShown, "GoogleSignInPageNotShownMessage")]
    public async Task Failed_SaysWhatDidNotAnswer_AndSignInCanBeTriedAgain(GoogleSignInOutcome outcome, string message)
    {
        using var google = new FakeGoogleAccount();
        await using var sysd = Sysd(google);
        await using var page = new Page(sysd, google);
        await Until(() => page.Vm.IsLoaded, "the first state");

        await page.Vm.SignInAsync();
        google.FailSignIn("within 60 s", outcome);
        await Until(() => page.Vm.HasProblem, "the failure");

        Assert.Equal("GoogleSignInFailedTitle", page.Vm.ProblemTitle);
        Assert.Contains(message, page.Vm.ProblemMessage);
        Assert.True(page.Vm.CanSignIn);

        // Trying again clears the message.
        await page.Vm.SignInAsync();
        Assert.False(page.Vm.HasProblem);
    }

    [Fact]
    public async Task SignOut_RemovesTheAccount_AndKeepsMicroG()
    {
        using var google = new FakeGoogleAccount(FakeGoogleAccount.SignedIn("user@example.org"));
        await using var sysd = Sysd(google);
        await using var page = new Page(sysd, google);
        await Until(() => page.Vm.IsLoaded, "the first state");
        Assert.True(page.Vm.ShowAccount);
        Assert.False(page.Vm.CanSignIn);

        await page.Vm.SignOutAsync();

        Assert.Equal(GoogleTier.MicroG, google.State.Tier);
        Assert.Equal(GoogleTier.MicroG, page.Vm.Tier);
        Assert.False(page.Vm.IsSignedIn);
        Assert.True(page.Vm.ShowSignIn);
        Assert.Equal(string.Empty, page.Vm.AccountText);
    }

    [Fact]
    public async Task AChangeMadeElsewhere_ReachesThePage()
    {
        using var google = new FakeGoogleAccount(FakeGoogleAccount.SignedIn("user@example.org"));
        await using var sysd = Sysd(google);
        await using var page = new Page(sysd, google);
        await Until(() => page.Vm.IsSignedIn, "the account");

        google.Change(s => s with { Tier = GoogleTier.None, Email = string.Empty });

        await Until(() => !page.Vm.IsSignedIn, "the sign-out made elsewhere");
        Assert.Equal(GoogleTier.None, page.Vm.Tier);
    }

    [Fact]
    public async Task AnOlderService_ShowsThePageCannotWork_AndOffersNoSignIn()
    {
        // A sysd without the Google account requests answers UnknownRequest.
        await using var sysd = FakeSysd.Running();
        await using var page = new Page(sysd);

        await page.Watch.WaitAsync(TimeSpan.FromSeconds(15));

        Assert.Equal("GoogleNotSupportedTitle", page.Vm.ProblemTitle);
        Assert.Equal("GoogleNotSupportedMessage", page.Vm.ProblemMessage);
        Assert.False(page.Vm.CanSignIn);
        Assert.False(page.Vm.ShowSignIn);
        Assert.False(page.Vm.CanChooseTier);
        Assert.Equal("GoogleTierNoneTitle", page.Vm.TierTitle);
    }

    [Fact]
    public async Task NoService_ShowsTheServiceProblem()
    {
        using var absent = new SysdClient("andruna-test-absent-" + Guid.NewGuid().ToString("N"), TimeSpan.FromMilliseconds(100));
        var vm = new GoogleViewModel(absent, absent, new KeyStrings(), new RecordingLauncher());
        using var stop = new CancellationTokenSource();

        var watch = vm.WatchAsync(stop.Token);
        await Until(() => vm.HasProblem, "the problem");
        stop.Cancel();
        await watch;

        Assert.Equal("ServiceNotRunningTitle", vm.ProblemTitle);
        Assert.False(vm.CanSignIn);
    }

    [Fact]
    public async Task OpenMicroGSettings_StartsMicroG()
    {
        using var google = new FakeGoogleAccount(FakeGoogleAccount.SignedIn("user@example.org"));
        await using var sysd = Sysd(google);
        await using var page = new Page(sysd, google);

        page.Vm.OpenMicroGSettings();

        Assert.Equal(new[] { "com.google.android.gms" }, page.Launcher.Opened);
        Assert.False(page.Vm.HasProblem);
    }

    [Fact]
    public async Task OpenMicroGSettings_SaysWhenItCannot()
    {
        using var google = new FakeGoogleAccount(FakeGoogleAccount.SignedIn("user@example.org"));
        await using var sysd = Sysd(google);
        await using var page = new Page(sysd, google, new RecordingLauncher(ok: false));

        page.Vm.OpenMicroGSettings();

        Assert.Equal("GoogleOpenMicroGFailedTitle", page.Vm.ProblemTitle);
        Assert.Equal("GoogleOpenMicroGFailedFormat:andruna-launch.exe is missing", page.Vm.ProblemMessage);
    }

    private static string StringsDir([CallerFilePath] string here = "") => Path.GetFullPath(Path.Combine(
        Path.GetDirectoryName(here)!, "..", "..", "src", "Andruna.Manager", "Strings"));

    private static Dictionary<string, string> Strings(string language) =>
        XDocument.Load(Path.Combine(StringsDir(), language, "Resources.resw"))
            .Root!.Elements("data")
            .ToDictionary(e => (string)e.Attribute("name")!, e => (string)e.Element("value")!);

    [Theory]
    [InlineData("en-US")]
    [InlineData("he-IL")]
    public void ThePage_NamesWhatNoTierOffers_InBothLanguages(string language)
    {
        var s = Strings(language);
        foreach (var key in new[]
                 {
                     "GoogleNeverIntro", "GoogleNeverIntegrityTitle", "GoogleNeverIntegrityText", "GoogleNeverPlayProtectTitle",
                     "GoogleNeverPlayProtectText", "GoogleNeverBillingTitle", "GoogleNeverBillingText", "GoogleNeverWidevineTitle",
                     "GoogleNeverWidevineText", "GoogleTierGoogleLabel", "GoogleTierNoneTitle", "GoogleTierMicroGTitle",
                 })
        {
            Assert.False(string.IsNullOrWhiteSpace(s[key]), key);
        }

        Assert.Contains("Play Integrity", s["GoogleNeverIntegrityTitle"]);
        Assert.Contains("SafetyNet", s["GoogleNeverIntegrityTitle"]);
        Assert.Contains("Play Protect", s["GoogleNeverPlayProtectTitle"]);
        Assert.Contains("Play Billing", s["GoogleNeverBillingTitle"]);
        Assert.Contains("Widevine", s["GoogleNeverWidevineTitle"]);
    }

    [Fact]
    public void ThePage_SaysBankingAndPaymentAppsRefuse()
    {
        Assert.Contains("banking and payment apps", Strings("en-US")["GoogleNeverIntro"]);
        Assert.Contains("הבנקים והתשלומים", Strings("he-IL")["GoogleNeverIntro"]);
    }

    [Fact]
    public void NoString_CallsAndrunaCertified()
    {
        // Andruna never claims a certification it does not have (docs/spec/07-google-services.md).
        foreach (var language in new[] { "en-US", "he-IL" })
        {
            var bad = Strings(language).Where(kv => kv.Value.Contains("certified", StringComparison.OrdinalIgnoreCase)).Select(kv => kv.Key);
            Assert.Equal(string.Empty, string.Join(", ", bad));
        }
    }
}
