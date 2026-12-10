using System.ComponentModel;
using System.Diagnostics;
using System.Globalization;

namespace Andruna.Manager.Core.Updates;

/// <summary>What the updater asks of the program around it.</summary>
public interface IUpdateHost
{
    /// <summary>Settings: check for updates automatically.</summary>
    bool AutoCheck { get; }

    /// <summary>Settings: install a waiting update when Andruna closes.</summary>
    bool AutoInstall { get; }

    /// <summary>The PC's connection costs by use, or is over its limit.</summary>
    bool IsMetered { get; }

    /// <summary>Whether a window may open by itself now (nothing runs full screen, no question is open).</summary>
    bool CanAsk { get; }

    /// <summary>The user has the program open: its window or one of its dialogs.</summary>
    bool IsOpen { get; }

    /// <summary>An app is being installed.</summary>
    bool IsInstallingApp { get; }

    /// <summary>Windows is shutting down or signing the user out.</summary>
    bool IsShuttingDown { get; }

    /// <summary>Asks whether to download a version.</summary>
    void AskDownload(UpdateRelease release);

    /// <summary>Asks when to install a downloaded version.</summary>
    void AskInstall(UpdateRelease release);

    /// <summary>The installer runs: the program ends.</summary>
    void ExitForInstaller();
}

/// <summary>What the updater needs to know about this copy of the program.</summary>
/// <param name="Source">Where updates come from.</param>
/// <param name="Folder">The updater's folder.</param>
/// <param name="CurrentVersion">The version that runs.</param>
/// <param name="Architecture">The installer file name's word for this PC: x64 or arm64.</param>
/// <param name="InstallFolder">Where this copy is installed; the installer gets it as its target.</param>
/// <param name="LanguageId">The Windows language id the installer's window uses.</param>
public sealed record UpdateOptions(UpdateSource Source, UpdateFolder Folder, string CurrentVersion, string Architecture, string InstallFolder, int LanguageId = 0)
{
    /// <summary>How long nothing may be open before a waiting update is installed.</summary>
    public TimeSpan Quiet { get; init; } = TimeSpan.FromSeconds(20);

    /// <summary>The free space of the drive a path is on.</summary>
    public Func<string, long> FreeSpace { get; init; } = path => new DriveInfo(Path.GetPathRoot(Path.GetFullPath(path))!).AvailableFreeSpace;

    /// <summary>What the installer needs beside the installed version until it has replaced it.</summary>
    public Func<string, long> InstallSpace { get; init; } = folder => (long)(Platform.AndrunaPaths.DirectorySize(folder) * 1.3) + (100L * 1024 * 1024);

    public TimeProvider Time { get; init; } = TimeProvider.System;

    public Func<double> Random { get; init; } = System.Random.Shared.NextDouble;
}

/// <summary>What the updater does now.</summary>
public enum UpdatePhase
{
    /// <summary>Nothing to do: up to date, or not checked yet.</summary>
    Idle,
    Checking,

    /// <summary>A newer version exists; the user has not agreed to download it.</summary>
    Available,
    Downloading,

    /// <summary>The whole file is here and is being verified.</summary>
    Verifying,
    Paused,

    /// <summary>The download broke off and continues by itself.</summary>
    WaitingToRetry,

    /// <summary>The network became metered after the download was agreed to.</summary>
    WaitingForUnmetered,

    /// <summary>Downloaded and verified.</summary>
    Ready,

    /// <summary>Installed once Andruna and its apps are closed.</summary>
    WaitingForClose,
    Installing,
}

/// <summary>A snapshot for the user interface.</summary>
public sealed record UpdateStatus
{
    public UpdatePhase Phase { get; init; }

    /// <summary>The version <see cref="Phase"/> is about.</summary>
    public UpdateRelease? Release { get; init; }

    /// <summary>A still newer version than the one being downloaded or waiting, not agreed to.</summary>
    public UpdateRelease? Newer { get; init; }

    /// <summary>Bytes downloaded so far.</summary>
    public long Received { get; init; }

    public DateTimeOffset? LastCheck { get; init; }

    /// <summary>Why the last check got no answer.</summary>
    public UpdateFailure CheckFailure { get; init; }

    /// <summary>Why the last download or installation did not work.</summary>
    public UpdateFailure Failure { get; init; }

    /// <summary>How the last update ended, until the user closed the message.</summary>
    public InstallOutcomeNotice? Notice { get; init; }
}

/// <summary>Why "Update now" did not start the installer.</summary>
public enum InstallNowResult
{
    Started,

    /// <summary>Apps are open, and the user has not agreed to close them.</summary>
    AppsOpen,

    /// <summary>An app is being installed; it would be cut off.</summary>
    InstallingApp,

    /// <summary>See <see cref="UpdateStatus.Failure"/>.</summary>
    Failed,
}

/// <summary>
/// Automatic updates (ADR 0193): checks for a newer version, asks before
/// downloading it, downloads it in the background and over restarts of the
/// program, and installs it when the user says so or when nothing is open.
/// Everything it has to remember is in <see cref="UpdateFolder"/>; the
/// user's agreement to one version is <see cref="UpdateState.Download"/>.
/// <see cref="Changed"/> is raised on any thread.
/// </summary>
public sealed class UpdateService : IDisposable
{
    private static readonly TimeSpan IdleTick = TimeSpan.FromSeconds(30);
    private static readonly TimeSpan BusyTick = TimeSpan.FromSeconds(3);

    /// <summary>How often a file may arrive broken before the download is given up.</summary>
    private const int MaxCorrupt = 3;

    private readonly UpdateOptions _options;
    private readonly UpdateHttp _http;
    private readonly IUpdateHost _host;
    private readonly IRunningWork _work;
    private readonly SemVersion _current;
    private readonly QuietGate _quiet;
    private readonly SemaphoreSlim _turn = new(1, 1);
    private readonly SemaphoreSlim _wake = new(0, 1);
    private readonly CancellationTokenSource _stop = new();
    private readonly Lock _lock = new();

    private UpdateState _state = new();
    private FileStream? _folderLock;
    private Process? _installer;
    private VerifiedInstaller? _held;
    private CancellationTokenSource? _downloadStop;
    private Task _download = Task.CompletedTask;
    private DateTimeOffset? _retryAt;
    private int _attempts;
    private long _received;
    private DateTimeOffset _reported;
    private bool _checking;
    private bool _downloading;
    private bool _verifying;
    private bool _metered;
    private bool _started;

    public UpdateService(UpdateOptions options, UpdateHttp http, IUpdateHost host, IRunningWork work)
    {
        _options = options;
        _http = http;
        _host = host;
        _work = work;
        _current = SemVersion.Parse(options.CurrentVersion) ?? throw new ArgumentException($"'{options.CurrentVersion}' is not a version", nameof(options));
        _quiet = new QuietGate(options.Quiet);
        Status = new UpdateStatus();
    }

    public event EventHandler? Changed;

    public UpdateStatus Status { get; private set; }

    /// <summary>An update waits for the program to close, so the process stays to install it.</summary>
    public bool HoldsProcess => Status.Phase == UpdatePhase.WaitingForClose;

    /// <summary>The running download, for callers that wait for it.</summary>
    internal Task DownloadTask => _download;

    internal UpdateState State => _state;

    private DateTimeOffset Now => _options.Time.GetUtcNow();

    /// <summary>Runs until cancelled. Nothing here throws to the caller.</summary>
    public async Task RunAsync(CancellationToken cancel)
    {
        using var stop = CancellationTokenSource.CreateLinkedTokenSource(cancel, _stop.Token);
        try
        {
            while (true)
            {
                await TickAsync(stop.Token).ConfigureAwait(false);
                var busy = Status.Phase is UpdatePhase.Downloading or UpdatePhase.WaitingForClose or UpdatePhase.Installing or UpdatePhase.WaitingToRetry;
                await _wake.WaitAsync(busy ? BusyTick : IdleTick, stop.Token).ConfigureAwait(false);
            }
        }
        catch (OperationCanceledException)
        {
        }
    }

    /// <summary>One look at everything that may be due.</summary>
    internal Task TickAsync(CancellationToken cancel = default) => TakeTurnAsync(
        async () =>
        {
            if (!Open() || InstallerRuns())
            {
                return;
            }

            var first = !_started;
            _started = true;
            if (_host.AutoCheck && UpdateSchedule.IsCheckDue(_state, Now, first))
            {
                await CheckAsync(cancel).ConfigureAwait(false);
            }

            await ContinueDownloadAsync().ConfigureAwait(false);
            Ask();
            await InstallWhenClosedAsync(cancel).ConfigureAwait(false);
        },
        wake: false,
        cancel);

    /// <summary>"Check now": also with automatic checks off. Asks about a version it finds, even one that was skipped.</summary>
    public Task CheckNowAsync() => TakeTurnAsync(async () =>
    {
        if (!Open() || InstallerRuns())
        {
            return;
        }

        if (await CheckAsync(_stop.Token).ConfigureAwait(false) && Offer() is { } offer)
        {
            Change(s => s with { Asked = new AskedVersion(offer.Version, Now), Skipped = null });
            _host.AskDownload(offer);
        }

        await ContinueDownloadAsync().ConfigureAwait(false);
    });

    /// <summary>
    /// "Download": the user agrees to this version. It replaces a download of
    /// another version; <paramref name="allowMetered"/> when the question
    /// said that the network is metered.
    /// </summary>
    public Task DownloadAsync(UpdateRelease release, bool allowMetered) => TakeTurnAsync(async () =>
    {
        if (!Open() || InstallerRuns())
        {
            return;
        }

        if (_state.Download is { } old && old.Release.Asset != release.Asset)
        {
            await StopDownloadAsync().ConfigureAwait(false);
            UpdateFolder.TryDelete(_options.Folder.PartialPath(old.Release.Asset));
        }

        _retryAt = null;
        _attempts = 0;
        Change(s => s with
        {
            Download = s.Download is { } d && d.Release.Asset == release.Asset
                ? d with { Paused = false, AllowMetered = d.AllowMetered || allowMetered }
                : new UpdateDownload(release, allowMetered),
            Failure = UpdateFailure.None,
            Skipped = s.Skipped == release.Version ? null : s.Skipped,
        });
        await ContinueDownloadAsync().ConfigureAwait(false);
    });

    /// <summary>"Later": asked again in a day, at the earliest.</summary>
    public Task LaterAsync(UpdateRelease release) => TakeTurnAsync(() =>
    {
        Change(s => s with { Asked = new AskedVersion(release.Version, Now) });
        return Task.CompletedTask;
    });

    /// <summary>"Skip this version": not asked again about this version.</summary>
    public Task SkipAsync(UpdateRelease release) => TakeTurnAsync(() =>
    {
        Change(s => s with { Skipped = release.Version });
        return Task.CompletedTask;
    });

    /// <summary>Stops the download and keeps what arrived; stays so over a restart.</summary>
    public Task PauseAsync() => TakeTurnAsync(async () =>
    {
        Change(s => s with { Download = s.Download is { } d ? d with { Paused = true } : null });
        await StopDownloadAsync().ConfigureAwait(false);
    });

    /// <summary>Continues a paused download, one waiting to try again, or (<paramref name="allowMetered"/>) one waiting for an unmetered network.</summary>
    public Task ResumeAsync(bool allowMetered = false) => TakeTurnAsync(async () =>
    {
        _retryAt = null;
        _attempts = 0;
        Change(s => s with { Download = s.Download is { } d ? d with { Paused = false, AllowMetered = d.AllowMetered || allowMetered } : null });
        await ContinueDownloadAsync().ConfigureAwait(false);
    });

    /// <summary>Ends the download, deletes what arrived and withdraws the agreement.</summary>
    public Task CancelAsync() => TakeTurnAsync(async () =>
    {
        if (_state.Download is not { } d)
        {
            return;
        }

        // First the agreement: whatever happens next, the download does not come back.
        Change(s => s with { Download = null, Failure = UpdateFailure.None, Asked = new AskedVersion(d.Release.Version, Now) });
        await StopDownloadAsync().ConfigureAwait(false);
        UpdateFolder.TryDelete(_options.Folder.PartialPath(d.Release.Asset));
        Report();
    });

    /// <summary>"Update when Andruna closes", or taking that back.</summary>
    public Task InstallAtCloseAsync(bool install) => TakeTurnAsync(() =>
    {
        Change(s => s with { Ready = s.Ready is { } r ? r with { AtClose = install, Prompted = true } : null, Failure = UpdateFailure.None });
        return Task.CompletedTask;
    });

    /// <summary>What "Update now" would close.</summary>
    public WorkSnapshot OpenWork() => Look();

    /// <summary>"Update now". Starts the installer, which starts the program again; with <paramref name="closeApps"/> open apps are closed first.</summary>
    public async Task<InstallNowResult> InstallNowAsync(bool closeApps)
    {
        var result = InstallNowResult.Failed;
        await TakeTurnAsync(async () =>
        {
            if (!Open() || InstallerRuns() || _state.Ready is null)
            {
                return;
            }

            if (_host.IsInstallingApp)
            {
                result = InstallNowResult.InstallingApp;
                return;
            }

            if (Look().AppsOpen && !closeApps)
            {
                result = InstallNowResult.AppsOpen;
                return;
            }

            if (await StartInstallerAsync(restart: true, _stop.Token).ConfigureAwait(false))
            {
                result = InstallNowResult.Started;
            }
        }).ConfigureAwait(false);
        return result;
    }

    /// <summary>The user closed the message about the last update.</summary>
    public Task DismissNoticeAsync() => TakeTurnAsync(() =>
    {
        Change(s => s with { Notice = null });
        return Task.CompletedTask;
    });

    /// <summary>The settings or the network changed: look again now.</summary>
    public void Wake()
    {
        try
        {
            _wake.Release();
        }
        catch (Exception e) when (e is SemaphoreFullException or ObjectDisposedException)
        {
            // It is awake already, or over.
        }
    }

    /// <summary>Stops a download where it is; the next start continues it.</summary>
    public void Dispose()
    {
        _stop.Cancel();
        _downloadStop?.Cancel();
        try
        {
            _download.Wait(TimeSpan.FromSeconds(5));
        }
        catch (AggregateException)
        {
        }

        _held?.Dispose();
        _installer?.Dispose();
        _folderLock?.Dispose();
    }

    private async Task TakeTurnAsync(Func<Task> act, bool wake = true, CancellationToken cancel = default)
    {
        await _turn.WaitAsync(cancel).ConfigureAwait(false);
        try
        {
            await act().ConfigureAwait(false);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            // The state could not be written (a full disk): nothing else may stop the program.
            lock (_lock)
            {
                _state = _state with { Failure = UpdateFailure.Disk };
            }
        }
        finally
        {
            _turn.Release();
        }

        Report();
        if (wake)
        {
            Wake();
        }
    }

    /// <summary>Takes the folder and reads the state, once; false while another manager has it.</summary>
    private bool Open()
    {
        if (_folderLock is not null)
        {
            return true;
        }

        _folderLock = _options.Folder.TryOpen();
        if (_folderLock is null)
        {
            return false;
        }

        var loaded = _options.Folder.Load();
        lock (_lock)
        {
            _state = loaded;
        }

        if (_state.Installing is { } attempt)
        {
            _installer = Running(attempt);
        }

        if (_installer is null)
        {
            Settle();
        }

        return true;
    }

    private static Process? Running(InstallAttempt attempt)
    {
        try
        {
            var process = Process.GetProcessById(attempt.ProcessId);
            if (process.StartTime.ToUniversalTime().Ticks == attempt.StartedTicks && !process.HasExited)
            {
                return process;
            }

            process.Dispose();
        }
        catch (Exception e) when (e is ArgumentException or InvalidOperationException or Win32Exception)
        {
            // It ended.
        }

        return null;
    }

    private bool InstallerRuns()
    {
        if (_installer is null)
        {
            return false;
        }

        if (!_installer.HasExited)
        {
            return true;
        }

        _installer.Dispose();
        _installer = null;
        Settle();
        return false;
    }

    /// <summary>Brings the state in line with the version that runs, how an installer ended, and the files there are.</summary>
    private void Settle()
    {
        _held?.Dispose();
        _held = null;
        Change(s =>
        {
            if (s.Installing is { } attempt)
            {
                s = s with { Installing = null };
                var done = SemVersion.Parse(attempt.Version) is { } target && _current.CompareTo(target) >= 0;
                var result = _options.Folder.ReadResult();
                if (done)
                {
                    s = s with { Notice = new InstallOutcomeNotice(attempt.Version, UpdateFailure.None), Failure = UpdateFailure.None };
                }
                else if (result != "busy")
                {
                    // "busy": an app was opened while the installer unpacked; it still waits for the close.
                    var failure = result == "in-use" ? UpdateFailure.FilesInUse : UpdateFailure.InstallerFailed;
                    s = s with
                    {
                        Notice = new InstallOutcomeNotice(attempt.Version, failure),
                        Failure = failure,
                        Ready = s.Ready is { } r ? r with { AtClose = false, Prompted = true } : null,
                    };
                }
            }

            // Installed, also by hand.
            if (s.Download is { } d && !IsNewer(d.Release))
            {
                s = s with { Download = null };
            }

            if (s.Ready is { } ready && (!IsNewer(ready.Release) || !File.Exists(_options.Folder.InstallerPath(ready.Release.Asset))))
            {
                s = s with { Ready = null };
            }

            return s with { Releases = s.Releases.Where(IsNewer).ToList() };
        });
        _options.Folder.CleanUp(_state);
    }

    private bool IsNewer(UpdateRelease release) => SemVersion.Parse(release.Version) is { } v && v.CompareTo(_current) > 0;

    private async Task<bool> CheckAsync(CancellationToken cancel, bool fresh = false)
    {
        _checking = true;
        Report();
        FeedResult answer;
        try
        {
            var etag = !fresh && _state.ETagVersion == _options.CurrentVersion ? _state.ETag : null;
            answer = await _http.FetchAsync(_options.Source, _options.Architecture, etag, cancel).ConfigureAwait(false);
        }
        finally
        {
            _checking = false;
        }

        if (answer.Failure != UpdateFailure.None)
        {
            Change(s => s with
            {
                CheckFailure = answer.Failure,
                FailedChecks = s.FailedChecks + 1,
                NextCheck = UpdateSchedule.AfterFailure(Now, s.FailedChecks + 1, answer.RetryAfter, _options.Random()),
            });
            return false;
        }

        if (answer.Releases is { } releases)
        {
            await TakeOverAsync(releases).ConfigureAwait(false);
        }

        Change(s => s with
        {
            ETag = answer.ETag,
            ETagVersion = _options.CurrentVersion,
            CheckFailure = UpdateFailure.None,
            FailedChecks = 0,
            LastCheck = Now,
            NextCheck = UpdateSchedule.AfterSuccess(Now, _options.Random()),
        });
        return true;
    }

    /// <summary>
    /// A new release list. A version that was withdrawn is neither downloaded
    /// nor installed any more; when the file of the version being downloaded
    /// was replaced, its download starts over with the new file.
    /// </summary>
    private async Task TakeOverAsync(IReadOnlyList<UpdateRelease> releases)
    {
        if (_state.Download is { } d)
        {
            var now = releases.FirstOrDefault(r => r.Version == d.Release.Version);
            if (now is null || now.Asset != d.Release.Asset)
            {
                await StopDownloadAsync().ConfigureAwait(false);
                UpdateFolder.TryDelete(_options.Folder.PartialPath(d.Release.Asset));
                Change(s => s with { Download = now is null ? null : d with { Release = now, ETag = null, CorruptCount = 0 } });
            }
        }

        if (_state.Ready is { } ready && !releases.Any(r => r.Version == ready.Release.Version && r.Asset.Sha256 == ready.Release.Asset.Sha256))
        {
            Change(s => s with { Ready = null });
            UpdateFolder.TryDelete(_options.Folder.InstallerPath(ready.Release.Asset));
        }

        Change(s => s with { Releases = releases.Where(IsNewer).ToList() });
    }

    /// <summary>The version to ask about: newer than this one and than what was already agreed to.</summary>
    private UpdateRelease? Offer()
    {
        if (ReleaseList.Choose(_state.Releases, _current, _state.Refused) is not { } release)
        {
            return null;
        }

        var version = SemVersion.Parse(release.Version)!;
        var known = new[] { _state.Download?.Release, _state.Ready?.Release };
        return known.All(k => k is null || version.CompareTo(SemVersion.Parse(k.Version)) > 0) ? release : null;
    }

    private void Ask()
    {
        if (!_host.CanAsk)
        {
            return;
        }

        if (_state.Ready is { Prompted: false } ready)
        {
            Change(s => s with { Ready = ready with { Prompted = true } });
            _host.AskInstall(ready.Release);
        }
        else if (_host.AutoCheck && Offer() is { } offer && UpdateSchedule.IsAskDue(_state, offer.Version, Now))
        {
            Change(s => s with { Asked = new AskedVersion(offer.Version, Now) });
            _host.AskDownload(offer);
        }
    }

    /// <summary>Starts or stops the download as the agreement, the network and the last attempt say.</summary>
    private async Task ContinueDownloadAsync()
    {
        _metered = _host.IsMetered;
        if (_state.Download is not { } d)
        {
            return;
        }

        var allowed = !d.Paused && (!_metered || d.AllowMetered);
        if (!allowed)
        {
            await StopDownloadAsync().ConfigureAwait(false);
            return;
        }

        if (!_download.IsCompleted || Now < _retryAt)
        {
            return;
        }

        if (!HasSpace(d.Release.Asset))
        {
            Change(s => s with { Failure = UpdateFailure.NoSpace });
            _retryAt = Now + UpdateSchedule.DownloadRetry(++_attempts, null);
            return;
        }

        _downloadStop?.Dispose();
        _downloadStop = CancellationTokenSource.CreateLinkedTokenSource(_stop.Token);
        var cancel = _downloadStop.Token;
        _received = _options.Folder.PartialLength(d.Release.Asset);
        _downloading = true;
        _download = Task.Run(() => RunDownloadAsync(d, cancel), CancellationToken.None);
    }

    private bool HasSpace(UpdateAsset asset)
    {
        var needed = asset.Size - _options.Folder.PartialLength(asset) + _options.InstallSpace(_options.InstallFolder);
        return _options.FreeSpace(_options.Folder.Path) >= needed;
    }

    private async Task StopDownloadAsync()
    {
        _downloadStop?.Cancel();
        await _download.ConfigureAwait(false);
    }

    /// <summary>One attempt, off any page or dialog. Never throws.</summary>
    private async Task RunDownloadAsync(UpdateDownload d, CancellationToken cancel)
    {
        var asset = d.Release.Asset;
        try
        {
            var result = await _http.DownloadAsync(
                asset,
                _options.Folder.PartialPath(asset),
                d.ETag,
                etag => Change(s => s.Download?.Release.Asset == asset ? s with { Download = s.Download with { ETag = etag } } : s),
                Progress,
                cancel).ConfigureAwait(false);
            if (result.Failure == UpdateFailure.None)
            {
                await AcceptFileAsync(d.Release, result.Resumed, cancel).ConfigureAwait(false);
                return;
            }

            if (result.Failure == UpdateFailure.AssetChanged)
            {
                await RefreshAssetAsync(d.Release, cancel).ConfigureAwait(false);
            }

            _attempts++;
            _retryAt = Now + UpdateSchedule.DownloadRetry(_attempts, result.RetryAfter);
            Change(s => s.Download is null ? s : s with { Failure = result.Failure });
        }
        catch (OperationCanceledException)
        {
            // Paused, cancelled, a metered network or the end of the program: the partial file stays.
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            _attempts++;
            _retryAt = Now + UpdateSchedule.DownloadRetry(_attempts, null);
        }
        finally
        {
            _downloading = false;
            _verifying = false;
            Report();
            Wake();
        }
    }

    /// <summary>
    /// The server has another file than the one agreed to, or none: asks for
    /// the list again. The same version's new file is taken over and starts
    /// from its first byte; a version that is gone is not downloaded.
    /// </summary>
    private async Task RefreshAssetAsync(UpdateRelease release, CancellationToken cancel)
    {
        var answer = await _http.FetchAsync(_options.Source, _options.Architecture, null, cancel).ConfigureAwait(false);
        if (answer.Releases is null)
        {
            return;
        }

        var now = answer.Releases.FirstOrDefault(r => r.Version == release.Version);
        if (now?.Asset == release.Asset)
        {
            return;
        }

        UpdateFolder.TryDelete(_options.Folder.PartialPath(release.Asset));
        Change(s => s.Download?.Release.Asset == release.Asset
            ? s with { Releases = answer.Releases.Where(IsNewer).ToList(), ETag = null, Download = now is null ? null : s.Download with { Release = now, ETag = null, CorruptCount = 0 } }
            : s);
        _attempts = 0;
    }

    private async Task AcceptFileAsync(UpdateRelease release, bool resumed, CancellationToken cancel)
    {
        _verifying = true;
        Report();
        var partial = _options.Folder.PartialPath(release.Asset);
        UpdateFailure failure;
        using (var verified = await InstallerVerifier.OpenAsync(partial, release, _options.Source, cancel).ConfigureAwait(false))
        {
            failure = verified.Failure;
        }

        switch (failure)
        {
            case UpdateFailure.None:
                File.Move(partial, _options.Folder.InstallerPath(release.Asset), overwrite: true);
                var replaced = _state.Ready;
                Change(s => s.Download?.Release.Asset == release.Asset
                    ? s with { Download = null, Ready = new ReadyUpdate(release), Failure = UpdateFailure.None }
                    : s);
                if (_state.Ready?.Release.Asset != release.Asset)
                {
                    // Cancelled at the last moment.
                    UpdateFolder.TryDelete(_options.Folder.InstallerPath(release.Asset));
                    break;
                }

                if (replaced is not null && replaced.Release.Asset.Sha256 != release.Asset.Sha256)
                {
                    UpdateFolder.TryDelete(_options.Folder.InstallerPath(replaced.Release.Asset));
                }

                _attempts = 0;
                _retryAt = null;
                break;

            case UpdateFailure.Untrusted:
                // The published file itself is wrong: it is not downloaded again.
                UpdateFolder.TryDelete(partial);
                Change(s => s with { Download = null, Failure = failure, Refused = [.. s.Refused.TakeLast(19), release.Asset.Sha256] });
                break;

            case UpdateFailure.Corrupt:
                UpdateFolder.TryDelete(partial);
                Change(s => s.Download is not { } d ? s : s with
                {
                    Download = d.CorruptCount + 1 >= MaxCorrupt ? null : d with { ETag = null, CorruptCount = d.CorruptCount + 1 },
                    Failure = failure,
                });

                // A file put together over several runs starts over at once; one that came whole waits.
                _attempts++;
                _retryAt = resumed ? null : Now + UpdateSchedule.DownloadRetry(_attempts, null);
                await RefreshAssetAsync(release, cancel).ConfigureAwait(false);
                break;

            default:
                _attempts++;
                _retryAt = Now + UpdateSchedule.DownloadRetry(_attempts, null);
                Change(s => s with { Failure = failure });
                break;
        }
    }

    private void Progress(long received)
    {
        Volatile.Write(ref _received, received);
        var now = Now;
        if (now - _reported >= TimeSpan.FromMilliseconds(250) || now < _reported)
        {
            _reported = now;
            Report();
        }
    }

    private WorkSnapshot Look()
    {
        try
        {
            return _work.Look();
        }
        catch (Win32Exception)
        {
            // What cannot be seen is taken as open.
            return new WorkSnapshot([], 1, false);
        }
    }

    /// <summary>Installs a waiting update once the program and its apps have been closed for a while.</summary>
    private async Task InstallWhenClosedAsync(CancellationToken cancel)
    {
        if (_state.Ready is not { AtClose: true } ready)
        {
            return;
        }

        if (!_host.AutoInstall)
        {
            Change(s => s with { Ready = ready with { AtClose = false } });
            return;
        }

        var busy = _host.IsOpen || _host.IsInstallingApp || _host.IsShuttingDown || Look().Any;
        if (_quiet.Observe(busy, Now))
        {
            _quiet.Observe(true, Now);
            await StartInstallerAsync(restart: false, cancel).ConfigureAwait(false);
        }
    }

    private async Task<bool> StartInstallerAsync(bool restart, CancellationToken cancel)
    {
        var release = _state.Ready!.Release;
        var path = _options.Folder.InstallerPath(release.Asset);
        bool Fail(UpdateFailure failure, bool keep)
        {
            _held?.Dispose();
            _held = null;
            Change(s => s with { Failure = failure, Installing = null, Ready = keep && s.Ready is { } r ? r with { AtClose = false } : null });
            if (!keep)
            {
                UpdateFolder.TryDelete(path);
            }

            return false;
        }

        if (!IsNewer(release))
        {
            return Fail(UpdateFailure.None, keep: false);
        }

        if (_options.FreeSpace(_options.InstallFolder) < _options.InstallSpace(_options.InstallFolder))
        {
            return Fail(UpdateFailure.NoSpace, keep: true);
        }

        // Verified again, and held open from here until it runs.
        _held?.Dispose();
        _held = await InstallerVerifier.OpenAsync(path, release, _options.Source, cancel).ConfigureAwait(false);
        if (_held.Failure != UpdateFailure.None)
        {
            return Fail(_held.Failure, keep: false);
        }

        if (restart)
        {
            await _work.CloseWindowsAsync(TimeSpan.FromSeconds(10), cancel).ConfigureAwait(false);
        }

        File.Delete(_options.Folder.ResultPath);
        try
        {
            _installer = Process.Start(new ProcessStartInfo(path, InstallerArguments(restart)) { UseShellExecute = false, WorkingDirectory = _options.Folder.Path })
                ?? throw new InvalidOperationException("no process");
            var attempt = new InstallAttempt(release.Version, _options.CurrentVersion, _installer.Id, _installer.StartTime.ToUniversalTime().Ticks);
            Change(s => s with { Installing = attempt, Failure = UpdateFailure.None });
        }
        catch (Exception e) when (e is Win32Exception or InvalidOperationException)
        {
            return Fail(UpdateFailure.InstallerStart, keep: true);
        }

        _host.ExitForInstaller();
        return true;
    }

    /// <summary>
    /// installer/README.md, "Updates". With a restart the installer shows its
    /// progress; without one it is silent and stops when something is open
    /// by the time it has unpacked. /D= comes last and is never quoted.
    /// </summary>
    private string InstallerArguments(bool restart) => string.Create(
        CultureInfo.InvariantCulture,
        $"/UPDATE {(restart ? "/RESTART" : "/S /IFIDLE")} /LANG={_options.LanguageId} /D={Path.TrimEndingDirectorySeparator(_options.InstallFolder)}");

    private void Change(Func<UpdateState, UpdateState> change)
    {
        lock (_lock)
        {
            var next = change(_state);
            if (ReferenceEquals(next, _state))
            {
                return;
            }

            _state = next;
            _options.Folder.Save(next);
        }

        Report();
    }

    private void Report()
    {
        UpdateStatus next;
        lock (_lock)
        {
            var s = _state;
            var offer = Offer();
            var active = s.Download?.Release ?? s.Ready?.Release;
            next = new UpdateStatus
            {
                Phase = Phase(s, offer),
                Release = active ?? offer,
                Newer = active is null ? null : offer,
                Received = s.Download is { } d ? (_downloading ? Volatile.Read(ref _received) : _options.Folder.PartialLength(d.Release.Asset)) : 0,
                LastCheck = s.LastCheck,
                CheckFailure = s.CheckFailure,
                Failure = s.Failure,
                Notice = s.Notice,
            };
            if (next == Status)
            {
                return;
            }

            Status = next;
        }

        Changed?.Invoke(this, EventArgs.Empty);
    }

    private UpdatePhase Phase(UpdateState s, UpdateRelease? offer) =>
        s.Installing is not null ? UpdatePhase.Installing
        : s.Download is { } d ? (
            d.Paused ? UpdatePhase.Paused
            : _verifying ? UpdatePhase.Verifying
            : _downloading ? UpdatePhase.Downloading
            : _metered && !d.AllowMetered ? UpdatePhase.WaitingForUnmetered
            : UpdatePhase.WaitingToRetry)
        : s.Ready is { } r ? (r.AtClose ? UpdatePhase.WaitingForClose : UpdatePhase.Ready)
        : _checking ? UpdatePhase.Checking
        : offer is not null ? UpdatePhase.Available
        : UpdatePhase.Idle;
}
