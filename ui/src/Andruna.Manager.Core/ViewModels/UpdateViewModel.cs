using System.Globalization;
using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Mvvm;
using Andruna.Manager.Core.Updates;

namespace Andruna.Manager.Core.ViewModels;

/// <summary>
/// The updater (ADR 0193) as the settings page, the navigation pane and the
/// message after an update show it. One for the whole run of the program,
/// so leaving a page changes nothing.
/// </summary>
public sealed class UpdateViewModel : ObservableObject
{
    private readonly Func<UpdateStatus> _source;
    private readonly IStrings _strings;
    private readonly Action<Action> _post;
    private readonly Func<bool> _autoInstall;
    private int _pending;

    /// <param name="source">The updater's state now.</param>
    /// <param name="strings">The texts.</param>
    /// <param name="post">Runs an action on the user interface's thread.</param>
    /// <param name="autoInstall">The setting "install waiting updates automatically".</param>
    public UpdateViewModel(Func<UpdateStatus> source, IStrings strings, Action<Action> post, Func<bool> autoInstall)
    {
        _source = source;
        _strings = strings;
        _post = post;
        _autoInstall = autoInstall;
        Status = source();
    }

    public UpdateStatus Status { get; private set; }

    private UpdatePhase Phase => Status.Phase;

    private string Version => SettingsViewModel.Unbroken(Status.Release?.Version ?? string.Empty);

    /// <summary>What the updater does now, in one sentence.</summary>
    public string Title => Phase switch
    {
        UpdatePhase.Checking => _strings.Get("UpdateChecking"),
        UpdatePhase.Available => _strings.Format("UpdateAvailable", Version, Size(Status.Release)),
        UpdatePhase.Downloading => _strings.Format("UpdateDownloading", Version),
        UpdatePhase.Verifying => _strings.Format("UpdateVerifying", Version),
        UpdatePhase.Paused => _strings.Format("UpdatePaused", Version),
        UpdatePhase.WaitingToRetry => _strings.Format("UpdateRetrying", Version),
        UpdatePhase.WaitingForUnmetered => _strings.Format("UpdateWaitsForUnmetered", Version),
        UpdatePhase.Ready => _strings.Format("UpdateReady", Version),
        UpdatePhase.WaitingForClose => _strings.Format("UpdateWaitsForClose", Version),
        UpdatePhase.Installing => _strings.Format("UpdateInstalling", Version),
        _ => Status.LastCheck is null ? _strings.Get("UpdateNeverChecked") : _strings.Get("UpdateUpToDate"),
    };

    public string LastCheckText => Status.LastCheck is { } at
        ? _strings.Format("UpdateLastCheck", at.ToLocalTime().ToString("g", CultureInfo.CurrentCulture))
        : string.Empty;

    /// <summary>Why the last check, download or installation did not work; empty when it did.</summary>
    public string FailureText => Explain(Status.Failure != UpdateFailure.None ? Status.Failure : Status.CheckFailure);

    public string NewerText => Status.Newer is { } newer
        ? _strings.Format("UpdateNewer", SettingsViewModel.Unbroken(newer.Version), Size(newer))
        : string.Empty;

    public bool ShowsProgress => Phase is UpdatePhase.Downloading or UpdatePhase.Verifying or UpdatePhase.Paused or UpdatePhase.WaitingToRetry or UpdatePhase.WaitingForUnmetered;

    /// <summary>0 to 100.</summary>
    public double Percent => Status.Release is { Asset.Size: > 0 } r ? Math.Clamp(100.0 * Status.Received / r.Asset.Size, 0, 100) : 0;

    private string PercentText => string.Create(CultureInfo.InvariantCulture, $"{Math.Floor(Percent):0}%");

    public string ProgressText => ShowsProgress && Status.Release is { } r
        ? _strings.Format("UpdateProgress", "‎" + PackageList.FormatSize((ulong)Status.Received) + "‎", Size(r), PercentText)
        : string.Empty;

    public bool CanCheck => Phase is UpdatePhase.Idle or UpdatePhase.Available or UpdatePhase.Ready or UpdatePhase.WaitingForClose;

    /// <summary>The version to ask about, when the user wants to see the question again.</summary>
    public UpdateRelease? Offer => Status.Newer ?? (Phase == UpdatePhase.Available ? Status.Release : null);

    public bool CanDownload => Offer is not null;

    public bool CanPause => Phase is UpdatePhase.Downloading or UpdatePhase.WaitingToRetry or UpdatePhase.WaitingForUnmetered;

    public bool CanResume => Phase is UpdatePhase.Paused or UpdatePhase.WaitingToRetry;

    public bool CanResumeMetered => Phase == UpdatePhase.WaitingForUnmetered;

    public bool CanCancel => CanPause || CanResume;

    public bool CanInstall => Phase is UpdatePhase.Ready or UpdatePhase.WaitingForClose;

    public bool CanInstallAtClose => Phase == UpdatePhase.Ready && _autoInstall();

    public bool CanTakeBackAtClose => Phase == UpdatePhase.WaitingForClose;

    /// <summary>The line in the navigation pane; empty when there is nothing to tell there.</summary>
    public string NavText => Phase switch
    {
        UpdatePhase.Available => _strings.Get("UpdateNavAvailable"),
        UpdatePhase.Downloading or UpdatePhase.Verifying or UpdatePhase.WaitingToRetry => _strings.Format("UpdateNavDownloading", PercentText),
        UpdatePhase.Paused or UpdatePhase.WaitingForUnmetered => _strings.Get("UpdateNavPaused"),
        UpdatePhase.Ready or UpdatePhase.WaitingForClose => _strings.Get("UpdateNavReady"),
        _ => string.Empty,
    };

    public bool HasNav => NavText.Length > 0;

    public bool HasNotice => Status.Notice is not null;

    public bool IsFailureNotice => Status.Notice is { Failure: not UpdateFailure.None };

    /// <summary>How the last update ended, shown once after it.</summary>
    public string NoticeTitle => Status.Notice switch
    {
        null => string.Empty,
        { Failure: UpdateFailure.None } n => _strings.Format("UpdateDoneTitle", SettingsViewModel.Unbroken(n.Version)),
        { } n => _strings.Format("UpdateNotDoneTitle", SettingsViewModel.Unbroken(n.Version)),
    };

    public string NoticeText => Explain(Status.Notice?.Failure ?? UpdateFailure.None);

    /// <summary>The updater changed something, on any thread. Changes that come while one waits for the thread become one.</summary>
    public void Refresh()
    {
        if (Interlocked.Exchange(ref _pending, 1) == 0)
        {
            _post(() =>
            {
                Interlocked.Exchange(ref _pending, 0);
                Status = _source();

                // No name: every property.
                OnPropertyChanged(string.Empty);
            });
        }
    }

    /// <summary>The question about a download: the version there is now, and the size.</summary>
    public static string OfferDetails(IStrings strings, string current, UpdateRelease release) =>
        strings.Format("UpdateOfferDetails", SettingsViewModel.Unbroken(current), Size(release));

    public static string ReadyDetails(IStrings strings, string current, UpdateRelease release) =>
        strings.Format("UpdateReadyDetails", SettingsViewModel.Unbroken(current), Size(release));

    /// <summary>What "Update now" closes.</summary>
    public static string CloseAppsText(IStrings strings, WorkSnapshot work)
    {
        var titles = work.Windows.Where(t => !string.IsNullOrWhiteSpace(t)).Distinct().Select(t => "⁨" + t + "⁩").ToList();
        return titles.Count > 0 ? strings.Format("UpdateCloseAppsList", string.Join(", ", titles)) : strings.Get("UpdateCloseAppsBackground");
    }

    public string Explain(UpdateFailure failure) => failure switch
    {
        UpdateFailure.None => string.Empty,
        UpdateFailure.Network => _strings.Get("UpdateFailNetwork"),
        UpdateFailure.Blocked => _strings.Get("UpdateFailBlocked"),
        UpdateFailure.RateLimited => _strings.Get("UpdateFailRateLimited"),
        UpdateFailure.Server => _strings.Get("UpdateFailServer"),
        UpdateFailure.AssetChanged => _strings.Get("UpdateFailAssetChanged"),
        UpdateFailure.NoSpace => _strings.Get("UpdateFailNoSpace"),
        UpdateFailure.Disk => _strings.Get("UpdateFailDisk"),
        UpdateFailure.Corrupt => _strings.Get("UpdateFailCorrupt"),
        UpdateFailure.Untrusted => _strings.Get("UpdateFailUntrusted"),
        UpdateFailure.InstallerStart => _strings.Get("UpdateFailInstallerStart"),
        UpdateFailure.FilesInUse => _strings.Get("UpdateFailFilesInUse"),
        _ => _strings.Get("UpdateFailInstallerFailed"),
    };

    /// <summary>Left to right as a whole, also in a Hebrew sentence.</summary>
    private static string Size(UpdateRelease? release) => "‎" + PackageList.FormatSize((ulong)(release?.Asset.Size ?? 0)) + "‎";
}
