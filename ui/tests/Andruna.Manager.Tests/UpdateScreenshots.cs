using System.Runtime.CompilerServices;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.Updates;

namespace Andruna.Manager.Tests;

/// <summary>
/// Not a test of behavior, like <see cref="Screenshots"/>: with
/// ANDRUNA_SCREENSHOTS set, renders the updater's windows and its part of
/// the settings page, from a Debug build that reads a release list on the
/// loopback address.
/// </summary>
public sealed class UpdateScreenshots
{
    private const long Size = 410_801_656;

    private const string Notes = """
        ## What's new

        - **Automatic updates.** Andruna tells you about a new version and asks before it downloads it ([how it works](https://example.org)).
        - Apps that play music keep playing when their window is closed.
        - The camera opens faster.

        ### Fixed

        - Some apps stopped when the language was changed while they ran.
        """;

    [Fact]
    public void RenderUpdates()
    {
        var output = Environment.GetEnvironmentVariable("ANDRUNA_SCREENSHOTS");
        if (string.IsNullOrEmpty(output))
        {
            return;
        }

        Directory.CreateDirectory(output);
        var work = Directory.CreateTempSubdirectory("andruna-screenshots-").FullName;
        using var sysd = new SysdHolder();
        foreach (var language in new[] { "hebrew", "english" })
        {
            foreach (var theme in new[] { "light", "dark" })
            {
                var suffix = $"{(language == "hebrew" ? "he" : "en")}-{theme}";
                var settings = Path.Combine(work, $"settings-{suffix}.json");
                File.WriteAllText(settings, $"{{ \"language\": \"{language}\", \"theme\": \"{theme}\" }}");

                void Shot(string name, string[] args, string variable, Func<UpdateServer, UpdateState> start)
                {
                    using var server = new UpdateServer();
                    var root = Path.Combine(work, $"{name}-{suffix}");
                    var folder = new UpdateFolder(Path.Combine(root, "updates"));
                    Directory.CreateDirectory(folder.Path);
                    var state = start(server);
                    folder.Save(state);
                    if (state.Ready is { } ready)
                    {
                        File.WriteAllText(folder.InstallerPath(ready.Release.Asset), "only its existence is looked at here");
                    }

                    if (state.Download is { } d)
                    {
                        using var partial = File.Create(folder.PartialPath(d.Release.Asset));
                        partial.SetLength(d.Release.Asset.Size * 43 / 100);
                    }

                    Screenshots.Run(args, settings, root, variable, Path.Combine(output, $"update-{name}-{suffix}.png"), new Dictionary<string, string>
                    {
                        ["ANDRUNA_UPDATE_RELEASES"] = server.Address + "releases",
                        ["ANDRUNA_UPDATE_SIGNER"] = new string('0', 40) + ":" + new string('0', 64),
                    });
                }

                static UpdateRelease Release(UpdateServer server, string version = "0.1.0-alpha.4") => new(
                    version, true, ReleaseNotes.ToPlainText(Notes), server.Publish(version, [1, 2, 3], Notes, digest: new string('a', 64), size: Size));

                var now = DateTimeOffset.UtcNow;
                const string Window = "ANDRUNA_MANAGER_SNAPSHOT";
                string[] page = ["--page", "updates"];
                Shot("offer", ["--background"], Window + "_UPDATE_OFFER", s =>
                {
                    Release(s);
                    return new UpdateState();
                });
                Shot("ready", ["--background"], Window + "_UPDATE_READY", s => new UpdateState { Ready = new ReadyUpdate(Release(s)), LastCheck = now, NextCheck = now.AddDays(1) });
                Shot("settings-none", page, Window, _ => new UpdateState());
                Shot("settings-available", page, Window, s =>
                {
                    Release(s);
                    return new UpdateState { Skipped = "0.1.0-alpha.4" };
                });
                Shot("settings-paused", page, Window, s => new UpdateState { Download = new UpdateDownload(Release(s), false) { Paused = true }, LastCheck = now, NextCheck = now.AddDays(1) });
                Shot("settings-ready", page, Window, s => new UpdateState
                {
                    Ready = new ReadyUpdate(Release(s)) { Prompted = true },
                    LastCheck = now,
                    NextCheck = now.AddDays(1),
                    Failure = UpdateFailure.FilesInUse,
                    Notice = new InstallOutcomeNotice("0.1.0-alpha.4", UpdateFailure.FilesInUse),
                });
                Shot("done", ["--page", "library"], Window, _ => new UpdateState { LastCheck = now, NextCheck = now.AddDays(1), Notice = new InstallOutcomeNotice("0.1.0-alpha.3", UpdateFailure.None) });
            }
        }

        Directory.Delete(work, recursive: true);
    }

    /// <summary>A sysd without apps, so the manager stays in the background.</summary>
    private sealed class SysdHolder : IDisposable
    {
        private readonly FakeSysd _sysd = new(
            (id, req) =>
            {
                if (req.Kind is SysdWire.Kind.WaitDialog or SysdWire.Kind.WaitEvents && req.TimeoutMs != 0)
                {
                    Thread.Sleep(500);
                }

                return req.Kind switch
                {
                    SysdWire.Kind.WaitDialog => TestWire.Encode(new SysdResponse.Dialogs(new DialogBatch([], null)), id),
                    SysdWire.Kind.WaitEvents => TestWire.Encode(new SysdResponse.Events(new SysdEventBatch(7, req.After == ulong.MaxValue ? 3 : req.After, false, [])), id),
                    _ => FakeSysd.Answer(id, req, []),
                };
            },
            SysdEndpoint.PipeNameForCurrentUser("screenshots"));

        public void Dispose() => _sysd.DisposeAsync().AsTask().Wait();
    }
}

/// <summary>The updater's view model: what the user reads and can press in each state.</summary>
public sealed class UpdateViewModelTests
{
    private static readonly UpdateRelease Release = new("0.1.0-alpha.4", true, string.Empty, new UpdateAsset(1, "x", "x", 400_000_000, "a"));

    private static Core.ViewModels.UpdateViewModel Vm(UpdateStatus status, bool autoInstall = true) => new(() => status, new KeyStrings(), a => a(), () => autoInstall);

    [Theory]
    [InlineData(UpdatePhase.Idle, "check", "")]
    [InlineData(UpdatePhase.Checking, "", "")]
    [InlineData(UpdatePhase.Available, "check download", "UpdateNavAvailable")]
    [InlineData(UpdatePhase.Downloading, "pause cancel", "UpdateNavDownloading:25%")]
    [InlineData(UpdatePhase.Verifying, "", "UpdateNavDownloading:25%")]
    [InlineData(UpdatePhase.Paused, "resume cancel", "UpdateNavPaused")]
    [InlineData(UpdatePhase.WaitingToRetry, "pause resume cancel", "UpdateNavDownloading:25%")]
    [InlineData(UpdatePhase.WaitingForUnmetered, "pause anyway cancel", "UpdateNavPaused")]
    [InlineData(UpdatePhase.Ready, "check now close", "UpdateNavReady")]
    [InlineData(UpdatePhase.WaitingForClose, "check now back", "UpdateNavReady")]
    [InlineData(UpdatePhase.Installing, "", "")]
    public void EachState_OffersWhatCanBeDone(UpdatePhase phase, string buttons, string nav)
    {
        var vm = Vm(new UpdateStatus { Phase = phase, Release = phase is UpdatePhase.Idle or UpdatePhase.Checking ? null : Release, Received = 100_000_000 });
        (bool, string)[] can =
        [
            (vm.CanCheck, "check"), (vm.CanDownload, "download"), (vm.CanPause, "pause"), (vm.CanResume, "resume"), (vm.CanResumeMetered, "anyway"),
            (vm.CanCancel, "cancel"), (vm.CanInstall, "now"), (vm.CanInstallAtClose, "close"), (vm.CanTakeBackAtClose, "back"),
        ];
        Assert.Equal(buttons, string.Join(' ', can.Where(c => c.Item1).Select(c => c.Item2)));
        Assert.Equal((nav, nav.Length > 0), (vm.NavText, vm.HasNav));
        Assert.StartsWith("Update", vm.Title, StringComparison.Ordinal);
    }

    [Fact]
    public void WithAutomaticInstallationOff_InstallingAtCloseIsNotOffered() =>
        Assert.False(Vm(new UpdateStatus { Phase = UpdatePhase.Ready, Release = Release }, autoInstall: false).CanInstallAtClose);

    [Fact]
    public void EveryFailure_HasItsOwnText()
    {
        var vm = Vm(new UpdateStatus { CheckFailure = UpdateFailure.Blocked });
        Assert.Equal("UpdateFailBlocked", vm.FailureText);
        var all = Enum.GetValues<UpdateFailure>().Where(f => f != UpdateFailure.None).Select(vm.Explain).ToList();
        Assert.Equal(all.Count, all.Distinct().Count());
        Assert.Equal(string.Empty, vm.Explain(UpdateFailure.None));
    }

    [Fact]
    public void ANewerVersion_CanBeLookedAtDuringADownload()
    {
        var vm = Vm(new UpdateStatus { Phase = UpdatePhase.Downloading, Release = Release, Newer = Release with { Version = "0.1.0-alpha.5" } });
        Assert.Equal("0.1.0-alpha.5", vm.Offer!.Version);
        Assert.StartsWith("UpdateNewer:", vm.NewerText, StringComparison.Ordinal);
    }

    [Fact]
    public void TheQuestionBeforeClosingApps_NamesThem()
    {
        var strings = new KeyStrings();
        Assert.Equal("UpdateCloseAppsList:⁨Notes⁩, ⁨פתקים⁩", Core.ViewModels.UpdateViewModel.CloseAppsText(strings, new WorkSnapshot(["Notes", "", "פתקים", "Notes"], 1, false)));
        Assert.Equal("UpdateCloseAppsBackground", Core.ViewModels.UpdateViewModel.CloseAppsText(strings, new WorkSnapshot([], 1, false)));
    }

    [Fact]
    public void TheResult_IsShownOnce_UntilItIsClosed()
    {
        Assert.False(Vm(new UpdateStatus()).HasNotice);
        var done = Vm(new UpdateStatus { Notice = new InstallOutcomeNotice("0.1.0-alpha.4", UpdateFailure.None) });
        Assert.True(done is { HasNotice: true, IsFailureNotice: false, NoticeText: "" });
        var failed = Vm(new UpdateStatus { Notice = new InstallOutcomeNotice("0.1.0-alpha.4", UpdateFailure.FilesInUse) });
        Assert.True(failed is { HasNotice: true, IsFailureNotice: true, NoticeText: "UpdateFailFilesInUse" });
    }

    [Fact]
    public void Changes_ReachThePage_AsOne()
    {
        var status = new UpdateStatus();
        var queue = new List<Action>();
        var vm = new Core.ViewModels.UpdateViewModel(() => status, new KeyStrings(), queue.Add, () => true);
        var raised = 0;
        vm.PropertyChanged += (_, _) => raised++;
        status = status with { Phase = UpdatePhase.Checking };
        vm.Refresh();
        vm.Refresh();
        Assert.Single(queue)();
        Assert.Equal((1, "UpdateChecking"), (raised, vm.Title));
    }
}
