using System.Diagnostics;
using Andruna.Manager.Core.Updates;

namespace Andruna.Manager.Tests;

/// <summary>
/// The updater through its production code, against an HTTP server on the
/// loopback address and signed stand-in installers (ADR 0193).
/// </summary>
public sealed class UpdateServiceTests(StandInInstallers installers) : IClassFixture<StandInInstallers>, IDisposable
{
    private const string Current = "0.1.0-alpha.3";
    private const string Next = "0.1.0-alpha.4";
    private const string Newer = "0.1.0-alpha.5";

    private readonly string _work = Directory.CreateTempSubdirectory("andruna-update-").FullName;
    private readonly UpdateServer _server = new();
    private readonly TestClock _clock = new();
    private readonly TestHost _host = new();
    private readonly TestWork _running = new();
    private readonly HttpClient _http = UpdateHttp.NewHttpClient();
    private readonly List<UpdateService> _services = [];

    private string Folder => Path.Combine(_work, "updates");

    private string Installed => Path.Combine(_work, "installed folder");

    public void Dispose()
    {
        _server.Dispose();
        _services.ForEach(s => s.Dispose());
        _http.Dispose();
        for (var i = 0; i < 20; i++)
        {
            try
            {
                Directory.Delete(_work, recursive: true);
                return;
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                Thread.Sleep(100);
            }
        }
    }

    /// <summary>A start of the program: what it knows comes from the folder only.</summary>
    private UpdateService Start(string current = Current, long freeSpace = long.MaxValue)
    {
        Directory.CreateDirectory(Installed);
        var options = new UpdateOptions(_server.Source(installers.Signer), new UpdateFolder(Folder), current, "x64", Installed, 1037)
        {
            Time = _clock,
            Random = () => 0.5,
            FreeSpace = _ => freeSpace,
            InstallSpace = _ => 1000,
        };
        var service = new UpdateService(options, new UpdateHttp(_http, TimeSpan.FromSeconds(10)), _host, _running);
        _services.Add(service);
        return service;
    }

    private void Stop(UpdateService service)
    {
        service.Dispose();
        _services.Remove(service);
    }

    private static async Task Until(Func<bool> condition, string what)
    {
        var clock = Stopwatch.StartNew();
        while (!condition())
        {
            Assert.True(clock.Elapsed < TimeSpan.FromSeconds(30), "timed out: " + what);
            await Task.Delay(10);
        }
    }

    /// <summary>Checks, agrees and downloads to the end.</summary>
    private async Task<UpdateService> Downloaded()
    {
        _server.Publish(Next, installers.Next);
        var service = Start();
        await service.TickAsync();
        await service.DownloadAsync(service.Status.Release!, allowMetered: false);
        await service.DownloadTask;
        Assert.Equal(UpdatePhase.Ready, service.Status.Phase);
        return service;
    }

    private long Partial => Directory.GetFiles(Folder, "*.partial") is [var file] ? new FileInfo(file).Length : 0;

    [Fact]
    public async Task NothingOfTheInstallerIsRequested_BeforeTheUserAgrees()
    {
        _server.Publish(Next, installers.Next, "## What's new\n\n- **Faster** [start](https://example.org).");
        var service = Start();
        for (var i = 0; i < 5; i++)
        {
            await service.TickAsync();
            _clock.Now += TimeSpan.FromDays(2);
        }

        Assert.Empty(_server.Downloads);
        Assert.Equal((UpdatePhase.Available, Next, "- Faster start."), (service.Status.Phase, service.Status.Release!.Version, service.Status.Release.Notes));

        await service.DownloadAsync(service.Status.Release!, allowMetered: false);
        await service.DownloadTask;
        Assert.Single(_server.Downloads);
    }

    [Fact]
    public async Task Requests_CarryNothingAboutTheUser()
    {
        await Downloaded();
        Assert.All(_server.Requests, r => Assert.Equal("Andruna-Updater", r.Headers["User-Agent"]));
        string[] known = ["Host", "User-Agent", "Accept", "X-GitHub-Api-Version", "If-None-Match", "Range", "If-Range", "traceparent"];
        Assert.Empty(_server.Requests.SelectMany(r => r.Headers.Keys).Except(known, StringComparer.OrdinalIgnoreCase));
    }

    [Fact]
    public async Task ADownload_IsVerified_AndAskedAboutOnce_AlsoOverRestarts()
    {
        var service = await Downloaded();
        await service.TickAsync();
        await service.TickAsync();
        Assert.Equal([Next], _host.AskedToInstall);

        Stop(service);
        var again = Start();
        await again.TickAsync();
        Assert.Equal(UpdatePhase.Ready, again.Status.Phase);
        Assert.Equal([Next], _host.AskedToInstall);

        // A verified file is not downloaded again.
        Assert.Single(_server.Downloads);
    }

    [Fact]
    public async Task Later_AsksAgainAfterADay_NotAtEveryStart_AndSkipNever()
    {
        _server.Publish(Next, installers.Next);
        for (var start = 0; start < 4; start++)
        {
            var service = Start();
            await service.TickAsync();
            await service.LaterAsync(service.Status.Release!);
            Assert.Equal(UpdatePhase.Available, service.Status.Phase);
            Stop(service);
            _clock.Now += TimeSpan.FromHours(2);
        }

        Assert.Single(_host.AskedToDownload);

        _clock.Now += TimeSpan.FromDays(1);
        var last = Start();
        await last.TickAsync();
        Assert.Equal(2, _host.AskedToDownload.Count);

        await last.SkipAsync(last.Status.Release!);
        _clock.Now += TimeSpan.FromDays(10);
        await last.TickAsync();
        Assert.Equal(2, _host.AskedToDownload.Count);

        // It stays in Settings, and "Check now" or a newer version asks.
        Assert.Equal(UpdatePhase.Available, last.Status.Phase);
        _server.Publish(Newer, installers.Newer);
        _clock.Now += TimeSpan.FromDays(2);
        await last.TickAsync();
        Assert.Equal([Next, Next, Newer], _host.AskedToDownload);
    }

    [Fact]
    public async Task WithTheAutomaticCheckOff_OnlyCheckNowAsks()
    {
        _server.Publish(Next, installers.Next);
        _host.AutoCheck = false;
        var service = Start();
        await service.TickAsync();
        _clock.Now += TimeSpan.FromDays(3);
        await service.TickAsync();
        Assert.Empty(_server.Requests);

        await service.CheckNowAsync();
        Assert.Single(_server.Requests);
        Assert.Equal([Next], _host.AskedToDownload);
        Assert.Equal(_clock.Now, service.Status.LastCheck);
    }

    [Fact]
    public async Task Checks_AreConditional_AndAboutDaily()
    {
        _server.Publish(Next, installers.Next);
        var service = Start();
        await service.TickAsync();
        _clock.Now += TimeSpan.FromHours(20);
        await service.TickAsync();
        Assert.Single(_server.Checks);

        _clock.Now += TimeSpan.FromHours(5);
        await service.TickAsync();
        Assert.Equal(2, _server.Checks.Count());
        Assert.True(_server.Checks.Last().Headers.ContainsKey("If-None-Match"));
        Assert.Equal(UpdatePhase.Available, service.Status.Phase);

        // A start checks too, but not twice within an hour.
        Stop(service);
        _clock.Now += TimeSpan.FromMinutes(30);
        service = Start();
        await service.TickAsync();
        Assert.Equal(2, _server.Checks.Count());
        Stop(service);
        _clock.Now += TimeSpan.FromMinutes(40);
        await Start().TickAsync();
        Assert.Equal(3, _server.Checks.Count());
    }

    [Theory]
    [InlineData(200, "text/html", "<html>blocked by your provider</html>", "", UpdateFailure.Blocked)]
    [InlineData(200, "application/json", "{\"message\":\"x\"}", "", UpdateFailure.Blocked)]
    [InlineData(403, "text/html", "<html>blocked</html>", "", UpdateFailure.Blocked)]
    [InlineData(403, "application/json", "{}", "X-RateLimit-Remaining: 0\r\nX-RateLimit-Reset: 99999999999\r\n", UpdateFailure.RateLimited)]
    [InlineData(429, "application/json", "{}", "Retry-After: 7200\r\n", UpdateFailure.RateLimited)]
    [InlineData(502, "text/plain", "bad gateway", "", UpdateFailure.Server)]
    public async Task AFailedCheck_IsQuiet_KeptForSettings_AndBacksOff(int status, string type, string body, string headers, UpdateFailure failure)
    {
        _server.Instead = (status, type, body, headers);
        var service = Start();
        await service.TickAsync();
        Assert.Equal((failure, UpdatePhase.Idle, null), (service.Status.CheckFailure, service.Status.Phase, service.Status.LastCheck));
        Assert.Empty(_host.AskedToDownload);

        _clock.Now += TimeSpan.FromMinutes(10);
        await service.TickAsync();
        Assert.Single(_server.Requests);
        if (failure == UpdateFailure.RateLimited)
        {
            _clock.Now += TimeSpan.FromMinutes(30);
            await service.TickAsync();
            Assert.Single(_server.Requests);
        }

        _server.Instead = null;
        _clock.Now += TimeSpan.FromDays(2);
        await service.TickAsync();
        Assert.Equal(UpdateFailure.None, service.Status.CheckFailure);
    }

    [Fact]
    public async Task AnEndedProcess_IsContinuedByTheNextStart_WithOnlyTheRemainingBytes()
    {
        var installer = installers.Next;
        _server.Publish(Next, installer);
        _server.HoldAfter = installer.Length / 2;
        Directory.CreateDirectory(Installed);

        // A process of its own, ended in the middle of the download.
        using (var child = Process.Start(new ProcessStartInfo("dotnet", ["exec", typeof(UpdateServiceTests).Assembly.Location, "download-update", _server.Address + "releases", _server.Address + "download/", Folder, Installed]) { CreateNoWindow = true })!)
        {
            await Until(() => _server.Sent >= _server.HoldAfter && Directory.Exists(Folder) && Partial >= installer.Length / 4, "half of the download");
            child.Kill();
            await child.WaitForExitAsync();
        }

        var arrived = Partial;
        Assert.InRange(arrived, installer.Length / 4, installer.Length - 1);
        _server.HoldAfter = null;

        // The process ran on the PC's clock.
        _clock.Now = DateTimeOffset.UtcNow;
        var service = Start();

        // Windows may let go of the ended process's files a moment later; the next look succeeds.
        await Until(() => service.TickAsync().IsCompletedSuccessfully && service.Status.Release is not null, "the folder");
        Assert.Empty(_host.AskedToDownload);
        await service.DownloadTask;

        Assert.Equal(2, _server.Downloads.Count());
        var rest = _server.Downloads.Last();
        Assert.Equal($"bytes={arrived}-", rest.Headers["Range"]);
        Assert.True(rest.Headers.ContainsKey("If-Range"));
        Assert.Equal((UpdatePhase.Ready, Next), (service.Status.Phase, service.Status.Release!.Version));
        Assert.Equal(0, Partial);
    }

    [Fact]
    public async Task ABrokenConnection_ContinuesByItself()
    {
        _server.Publish(Next, installers.Next);
        _server.CutAfter = 1024 * 1024;
        var service = Start();
        await service.TickAsync();
        await service.DownloadAsync(service.Status.Release!, allowMetered: false);
        await service.DownloadTask;
        Assert.Equal((UpdatePhase.WaitingToRetry, UpdateFailure.Network), (service.Status.Phase, service.Status.Failure));
        var arrived = service.Status.Received;
        Assert.True(arrived > 0);

        _clock.Now += TimeSpan.FromMinutes(1);
        await service.TickAsync();
        await service.DownloadTask;
        Assert.Equal((UpdatePhase.Ready, UpdateFailure.None), (service.Status.Phase, service.Status.Failure));
        Assert.Equal($"bytes={arrived}-", _server.Downloads.Last().Headers["Range"]);
    }

    /// <summary>Downloads a part of the version, then stops the program.</summary>
    private async Task StopInTheMiddle(bool pause = false)
    {
        _server.HoldAfter = 1024 * 1024;
        var service = Start();
        await service.TickAsync();
        await service.DownloadAsync(service.Status.Release!, allowMetered: false);
        await Until(() => Partial >= 512 * 1024, "a part of the download");
        if (pause)
        {
            await service.PauseAsync();
            Assert.Equal(UpdatePhase.Paused, service.Status.Phase);
        }

        Stop(service);
        Assert.InRange(Partial, 1, 2 * 1024 * 1024);
        _server.HoldAfter = null;
    }

    [Fact]
    public async Task AServerWithoutRanges_StartsTheFileOver()
    {
        _server.Publish(Next, installers.Next);
        await StopInTheMiddle();
        _server.Ranges = false;

        var service = Start();
        await service.TickAsync();
        await service.DownloadTask;
        Assert.True(_server.Downloads.Last().Headers.ContainsKey("Range"));
        Assert.Equal(UpdatePhase.Ready, service.Status.Phase);
    }

    [Fact]
    public async Task AFileReplacedBetweenTwoRuns_IsNeverJoinedWithTheOldOne()
    {
        _server.Publish(Next, installers.Next);
        await StopInTheMiddle();

        // The same version, another file; the program does not check at this start.
        var replaced = _server.Publish(Next, installers.Rebuilt);
        var service = Start();
        await service.TickAsync();
        await service.DownloadTask;
        _clock.Now += TimeSpan.FromMinutes(2);
        await service.TickAsync();
        await service.DownloadTask;

        Assert.Equal((UpdatePhase.Ready, replaced.Sha256), (service.Status.Phase, service.Status.Release!.Asset.Sha256));
        Assert.Equal(installers.Rebuilt, File.ReadAllBytes(Directory.GetFiles(Folder, "*-setup.exe").Single()));
    }

    [Fact]
    public async Task AWithdrawnVersion_IsNotDownloadedAnyMore()
    {
        _server.Publish(Next, installers.Next);
        await StopInTheMiddle();
        _server.Withdraw(Next);

        _clock.Now += TimeSpan.FromDays(2);
        var service = Start();
        await service.TickAsync();
        Assert.Equal((UpdatePhase.Idle, 0L), (service.Status.Phase, Partial));
    }

    [Fact]
    public async Task APausedDownload_StaysPausedOverARestart()
    {
        _server.Publish(Next, installers.Next);
        await StopInTheMiddle(pause: true);

        var service = Start();
        await service.TickAsync();
        _clock.Now += TimeSpan.FromDays(3);
        await service.TickAsync();
        Assert.Equal(UpdatePhase.Paused, service.Status.Phase);
        Assert.Single(_server.Downloads);
        Assert.Equal(Partial, service.Status.Received);

        var arrived = Partial;
        await service.ResumeAsync();
        await service.DownloadTask;
        Assert.Equal(UpdatePhase.Ready, service.Status.Phase);
        Assert.Equal($"bytes={arrived}-", _server.Downloads.Last().Headers["Range"]);
    }

    [Fact]
    public async Task Cancel_DeletesTheFile_AndWithdrawsTheAgreement_AlsoOverARestart()
    {
        _server.Publish(Next, installers.Next);
        _server.HoldAfter = 1024 * 1024;
        var service = Start();
        await service.TickAsync();
        await service.DownloadAsync(service.Status.Release!, allowMetered: false);
        await Until(() => Partial >= 512 * 1024, "a part of the download");
        await service.CancelAsync();
        Assert.Equal((UpdatePhase.Available, 0L), (service.Status.Phase, Partial));

        Stop(service);
        var again = Start();
        await again.TickAsync();
        _clock.Now += TimeSpan.FromHours(3);
        await again.TickAsync();
        Assert.Single(_server.Downloads);

        // Not asked again the same day either.
        Assert.Single(_host.AskedToDownload);
    }

    [Fact]
    public async Task ANewerVersionDuringADownload_IsAskedAbout_NotDownloadedOnTheOldAgreement()
    {
        _server.Publish(Next, installers.Next);
        await StopInTheMiddle();
        _server.Publish(Newer, installers.Newer);
        _server.HoldAfter = 512 * 1024;

        _clock.Now += TimeSpan.FromDays(2);
        var service = Start();
        await service.TickAsync();
        await Until(() => _server.Downloads.Count() == 2, "the second request");
        Assert.Equal([Next, Newer], _host.AskedToDownload);
        Assert.All(_server.Downloads, r => Assert.Contains(Next, r.Path, StringComparison.Ordinal));
        Assert.Equal((Next, Newer), (service.Status.Release!.Version, service.Status.Newer!.Version));

        // Agreeing to the newer one replaces the older download.
        _server.HoldAfter = null;
        await service.DownloadAsync(service.Status.Newer!, allowMetered: false);
        await service.DownloadTask;
        Assert.Equal((UpdatePhase.Ready, Newer), (service.Status.Phase, service.Status.Release!.Version));
        Assert.False(_server.Downloads.Last().Headers.ContainsKey("Range"));
        Assert.Single(Directory.GetFiles(Folder, "*-setup.exe"));
        Assert.Equal(0, Partial);
    }

    [Fact]
    public async Task AMeteredNetwork_PausesADownloadAgreedToWithoutOne_UntilItEndsOrTheUserSaysSo()
    {
        _server.Publish(Next, installers.Next);
        _server.HoldAfter = 1024 * 1024;
        var service = Start();
        await service.TickAsync();
        await service.DownloadAsync(service.Status.Release!, allowMetered: false);
        await Until(() => Partial >= 512 * 1024, "a part of the download");

        _host.IsMetered = true;
        await service.TickAsync();
        Assert.Equal(UpdatePhase.WaitingForUnmetered, service.Status.Phase);
        _host.IsMetered = false;
        await service.TickAsync();
        Assert.Equal(UpdatePhase.Downloading, service.Status.Phase);

        _host.IsMetered = true;
        await service.TickAsync();
        _server.HoldAfter = null;
        await service.ResumeAsync(allowMetered: true);
        await service.DownloadTask;
        Assert.Equal(UpdatePhase.Ready, service.Status.Phase);
    }

    [Fact]
    public async Task AgreementGivenOnAMeteredNetwork_CountsForIt()
    {
        _server.Publish(Next, installers.Next);
        _host.IsMetered = true;
        var service = Start();
        await service.TickAsync();
        Assert.Empty(_server.Downloads);
        await service.DownloadAsync(service.Status.Release!, allowMetered: true);
        await service.DownloadTask;
        Assert.Equal(UpdatePhase.Ready, service.Status.Phase);
    }

    [Fact]
    public async Task WithoutSpace_NothingIsRequested()
    {
        _server.Publish(Next, installers.Next);
        var service = Start(freeSpace: installers.Next.Length + 500);
        await service.TickAsync();
        await service.DownloadAsync(service.Status.Release!, allowMetered: false);
        Assert.Equal((UpdatePhase.WaitingToRetry, UpdateFailure.NoSpace), (service.Status.Phase, service.Status.Failure));
        Assert.Empty(_server.Downloads);
    }

    [Theory]
    [InlineData("other signer")]
    [InlineData("unsigned")]
    [InlineData("tampered")]
    [InlineData("old version")]
    [InlineData("other product")]
    public async Task AnInstallerThatIsNotOurs_IsRefused_AndNotDownloadedAgain(string what)
    {
        // GitHub's digest matches: it comes from the same place as the file.
        _server.Publish(Next, what switch
        {
            "other signer" => installers.OtherSigner,
            "unsigned" => installers.Unsigned,
            "tampered" => installers.Tampered,
            "old version" => installers.Old,
            _ => installers.OtherProduct,
        });
        var service = Start();
        await service.TickAsync();
        await service.DownloadAsync(service.Status.Release!, allowMetered: false);
        await service.DownloadTask;

        Assert.Equal((UpdatePhase.Idle, UpdateFailure.Untrusted), (service.Status.Phase, service.Status.Failure));
        Assert.Empty(Directory.GetFiles(Folder, "*.exe"));
        Assert.Equal(0, Partial);
        await service.CheckNowAsync();
        Assert.Single(_server.Downloads);
        Assert.Single(_host.AskedToDownload);
    }

    [Fact]
    public async Task AfterARefusedVersion_TheNextOlderOneIsOffered()
    {
        // How a PC that missed the release announcing a new certificate reaches it.
        _server.Publish(Next, installers.Next);
        _server.Publish(Newer, installers.OtherSigner);
        var service = Start();
        await service.TickAsync();
        Assert.Equal(Newer, service.Status.Release!.Version);
        await service.DownloadAsync(service.Status.Release!, allowMetered: false);
        await service.DownloadTask;
        Assert.Equal((UpdatePhase.Available, Next), (service.Status.Phase, service.Status.Release!.Version));
    }

    [Fact]
    public async Task AFileThatArrivesBroken_IsGivenUpAfterThreeTimes()
    {
        _server.Publish(Next, installers.Next, digest: new string('a', 64));
        var service = Start();
        await service.TickAsync();
        await service.DownloadAsync(service.Status.Release!, allowMetered: false);
        for (var i = 0; i < 6; i++)
        {
            await service.DownloadTask;
            _clock.Now += TimeSpan.FromMinutes(20);
            await service.TickAsync();
        }

        Assert.Equal(3, _server.Downloads.Count());
        Assert.Equal((UpdatePhase.Available, UpdateFailure.Corrupt), (service.Status.Phase, service.Status.Failure));
        Assert.Empty(Directory.GetFiles(Folder, "*.partial"));
    }

    private string Ran => Path.Combine(Installed, "ran.txt");

    [Fact]
    public async Task UpdateNow_RunsTheInstaller_AndTheNextStartTellsTheResult()
    {
        var service = await Downloaded();
        Assert.Equal(InstallNowResult.Started, await service.InstallNowAsync(closeApps: false));
        Assert.Equal((UpdatePhase.Installing, 1), (service.Status.Phase, _host.Exits));
        await Until(() => File.Exists(Ran), "the installer");
        Assert.EndsWith($"/UPDATE /RESTART /LANG=1037 /D={Installed}", File.ReadAllText(Ran), StringComparison.Ordinal);
        Stop(service);

        // The installed program is the new version now.
        var updated = Start(current: Next);
        await updated.TickAsync();
        await Until(() => updated.TickAsync().IsCompletedSuccessfully && updated.Status.Phase == UpdatePhase.Idle, "the installer's end");
        Assert.Equal(new InstallOutcomeNotice(Next, UpdateFailure.None), updated.Status.Notice);
        await updated.DismissNoticeAsync();
        Assert.Null(updated.Status.Notice);

        // Windows may hold the file of a process that just ended; what is left then goes at a later start.
        var last = updated;
        for (var starts = 0; starts < 50 && Directory.GetFiles(Folder, "*.exe").Length > 0; starts++)
        {
            await Task.Delay(100);
            Stop(last);
            last = Start(current: Next);
            await last.TickAsync();
        }

        Assert.Empty(Directory.GetFiles(Folder, "*.exe"));
    }

    [Fact]
    public async Task UpdateNow_AsksBeforeClosingApps_AndNeverCutsOffAnInstall()
    {
        var service = await Downloaded();
        _running.Now = new WorkSnapshot(["Notes"], 0, false);
        Assert.Equal(InstallNowResult.AppsOpen, await service.InstallNowAsync(closeApps: false));
        Assert.Equal((0, 0), (_running.Closed, _host.Exits));

        _host.IsInstallingApp = true;
        Assert.Equal(InstallNowResult.InstallingApp, await service.InstallNowAsync(closeApps: true));
        _host.IsInstallingApp = false;

        Assert.Equal(InstallNowResult.Started, await service.InstallNowAsync(closeApps: true));
        Assert.Equal((1, 1), (_running.Closed, _host.Exits));
    }

    [Theory]
    [InlineData("in-use", UpdateFailure.FilesInUse)]
    [InlineData("started", UpdateFailure.InstallerFailed)]
    [InlineData(null, UpdateFailure.InstallerFailed)]
    public async Task AFailedInstallation_IsTold_AndTheUpdateStaysForAnotherTry(string? result, UpdateFailure failure)
    {
        if (result is not null)
        {
            Directory.CreateDirectory(Installed);
            File.WriteAllText(Path.Combine(Installed, "result.txt"), $"[result]\r\nstatus={result}\r\n");
        }

        var service = await Downloaded();
        Assert.Equal(InstallNowResult.Started, await service.InstallNowAsync(closeApps: false));
        Stop(service);

        var again = Start();
        await Until(() => again.TickAsync().IsCompletedSuccessfully && again.Status.Notice is not null, "the installer's end");
        Assert.Equal(new InstallOutcomeNotice(Next, failure), again.Status.Notice);
        Assert.Equal((UpdatePhase.Ready, failure), (again.Status.Phase, again.Status.Failure));
        Assert.Equal(InstallNowResult.Started, await again.InstallNowAsync(closeApps: false));
    }

    [Fact]
    public async Task AWaitingUpdate_IsInstalledOnlyWhenNothingIsOpenForAWhile()
    {
        var service = await Downloaded();
        _host.IsOpen = true;
        await service.InstallAtCloseAsync(true);
        Assert.True(service.HoldsProcess);

        async Task Pass(int seconds)
        {
            for (var i = 0; i < seconds; i += 5)
            {
                await service.TickAsync();
                _clock.Now += TimeSpan.FromSeconds(5);
            }
        }

        await Pass(60);
        _host.IsOpen = false;
        _running.Now = new WorkSnapshot([], 1, false); // music, without a window
        await Pass(60);
        _running.Now = WorkSnapshot.None;
        await Pass(15);
        _running.Now = new WorkSnapshot(["Notes"], 0, false);
        await Pass(5);
        _running.Now = WorkSnapshot.None;
        await Pass(15);
        _host.IsShuttingDown = true;
        await Pass(60);
        Assert.Equal(0, _host.Exits);

        _host.IsShuttingDown = false;
        await Pass(30);
        Assert.Equal((1, 0), (_host.Exits, _running.Closed));
        await Until(() => File.Exists(Ran), "the installer");
        Assert.EndsWith($"/UPDATE /S /IFIDLE /LANG=1037 /D={Installed}", File.ReadAllText(Ran), StringComparison.Ordinal);
    }

    [Fact]
    public async Task AnAppOpenedWhileTheInstallerUnpacks_PostponesTheUpdate()
    {
        Directory.CreateDirectory(Installed);
        File.WriteAllText(Path.Combine(Installed, "result.txt"), "[result]\r\nstatus=busy\r\n");
        File.WriteAllText(Path.Combine(Installed, "hold.txt"), string.Empty);
        var service = await Downloaded();
        await service.InstallAtCloseAsync(true);
        await service.TickAsync();
        _clock.Now += TimeSpan.FromSeconds(21);
        await service.TickAsync();
        Assert.Equal(1, _host.Exits);
        Stop(service);

        // The app's manager starts while the installer runs: it waits for it and asks nothing.
        var other = Start();
        _running.Now = new WorkSnapshot(["Notes"], 0, false);
        await other.TickAsync();
        Assert.Equal(UpdatePhase.Installing, other.Status.Phase);
        File.Delete(Path.Combine(Installed, "hold.txt"));
        await Until(() => other.TickAsync().IsCompletedSuccessfully && other.Status.Phase != UpdatePhase.Installing, "the installer's end");
        Assert.Equal((UpdatePhase.WaitingForClose, null), (other.Status.Phase, other.Status.Notice));
    }

    [Fact]
    public async Task WithAutomaticInstallationOff_AWaitingUpdateIsNotInstalled()
    {
        var service = await Downloaded();
        await service.InstallAtCloseAsync(true);
        _host.AutoInstall = false;
        for (var i = 0; i < 10; i++)
        {
            await service.TickAsync();
            _clock.Now += TimeSpan.FromSeconds(10);
        }

        Assert.Equal((UpdatePhase.Ready, 0), (service.Status.Phase, _host.Exits));
        Assert.Equal(InstallNowResult.Started, await service.InstallNowAsync(closeApps: false));
    }

    [Fact]
    public async Task AnInstallerChangedAfterTheDownload_DoesNotRun()
    {
        var service = await Downloaded();
        File.WriteAllBytes(Directory.GetFiles(Folder, "*-setup.exe").Single(), installers.OtherSigner);
        Assert.Equal(InstallNowResult.Failed, await service.InstallNowAsync(closeApps: false));
        Assert.Equal((UpdatePhase.Available, 0), (service.Status.Phase, _host.Exits));
        Assert.Empty(Directory.GetFiles(Folder, "*.exe"));
        Assert.False(File.Exists(Ran));
    }

    [Fact]
    public async Task ASecondManagerOfTheSameUser_StaysOutOfTheFolder()
    {
        var first = await Downloaded();
        var second = Start();
        await second.TickAsync();
        Assert.Equal(UpdatePhase.Idle, second.Status.Phase);
        Stop(first);
        await second.TickAsync();
        Assert.Equal(UpdatePhase.Ready, second.Status.Phase);
    }

    [Fact]
    public async Task TheLoop_ChecksDownloadsAndReportsProgress()
    {
        _server.Publish(Next, installers.Next);
        var service = Start();
        var received = new List<long>();
        service.Changed += (_, _) =>
        {
            lock (received)
            {
                received.Add(service.Status.Received);
            }
        };
        using var stop = new CancellationTokenSource();
        var loop = service.RunAsync(stop.Token);
        await Until(() => service.Status.Phase == UpdatePhase.Available && _host.AskedToDownload.Count == 1, "the question");
        await service.DownloadAsync(service.Status.Release!, allowMetered: false);
        await Until(() => _host.AskedToInstall.Count == 1, "the second question");
        await stop.CancelAsync();
        await loop;
        Assert.Contains(received, r => r > 0);
    }
}
