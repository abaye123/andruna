using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Mvvm;
using Andruna.Manager.Core.Platform;
using Andruna.Manager.Core.Sysd;

namespace Andruna.Manager.Core.ViewModels;

/// <summary>Where the install dialog stands.</summary>
public enum InstallStage
{
    /// <summary>sysd reads and verifies the file.</summary>
    Inspecting,

    /// <summary>The details are shown; the user confirms or cancels.</summary>
    Confirm,

    /// <summary>sysd installs (and compiles) the package.</summary>
    Installing,

    /// <summary>The package is installed.</summary>
    Done,

    /// <summary>Inspecting or installing failed; <see cref="InstallViewModel.Problem"/> says why.</summary>
    Failed,

    /// <summary>The running sysd cannot install packages yet.</summary>
    Unavailable,

    /// <summary>The user cancelled the install and sysd removed what it had written.</summary>
    Cancelled,
}

/// <summary>
/// The install confirmation (P-10, P-12): sysd reads and verifies the
/// package file (InspectPackage), the dialog shows the app's name, icon,
/// version, signer and permissions, and installs on confirmation
/// (BeginInstall, then WaitInstall until it ends), showing each step of the
/// install with the fraction sysd reports, and a bar without a fraction where
/// sysd cannot tell (dex2oat). Cancel stops the install in sysd, which removes
/// what it wrote. A sysd without BeginInstall installs with InstallPackage,
/// without steps and without cancel. Nothing is parsed in the manager: APK
/// parsing and signature checks are sysd's (04-security.md).
/// </summary>
public sealed class InstallViewModel : ObservableObject
{
    private readonly ServiceConnection _service;
    private readonly IStrings _strings;
    private readonly string _locale;
    private InstallStage _stage = InstallStage.Inspecting;
    private PackageDetails? _details;
    private InstallOutcome? _outcome;
    private UserMessage? _problem;
    private InstallProgress? _progress;
    private ulong? _installId;
    private bool _legacy;
    private bool _cancelRequested;
    private bool _cancelling;
    private bool _cancelRefused;
    private bool _asksLinks;
    private bool _opensLinks = true;
    private bool _linksFailed;
    private bool _addsToDesktop;
    private bool _desktopFailed;
    private string? _googleHint;

    /// <summary>How long one WaitInstall waits for a new report; a cancel waits at most this long for its turn on the connection.</summary>
    public uint WaitMs { get; init; } = 500;

    public InstallViewModel(string filePath, ServiceConnection service, IStrings strings, string locale)
        : this([filePath], service, strings, locale)
    {
    }

    /// <summary>
    /// Several files are one install, as one Android install session: the
    /// base APK and its splits, or bundle files of one app.
    /// </summary>
    public InstallViewModel(IReadOnlyList<string> filePaths, ServiceConnection service, IStrings strings, string locale)
    {
        if (filePaths.Count == 0)
        {
            throw new ArgumentException("no file to install", nameof(filePaths));
        }

        FilePaths = filePaths;
        _service = service;
        _strings = strings;
        _locale = locale;
    }

    /// <summary>What the file must turn out to be when Andruna itself got it, or null for a file the user chose.</summary>
    public ExpectedApp? Expected { get; init; }

    /// <summary>All files of the install.</summary>
    public IReadOnlyList<string> FilePaths { get; }

    /// <summary>The first file (the one named in the dialog).</summary>
    public string FilePath => FilePaths[0];

    public string FileName => Path.GetFileName(FilePath);

    public InstallStage Stage
    {
        get => _stage;
        private set
        {
            if (SetProperty(ref _stage, value))
            {
                OnPropertyChanged(nameof(IsBusy));
                OnPropertyChanged(nameof(CanInstall));
                OnPropertyChanged(nameof(StatusText));
                OnProgressChanged();
            }
        }
    }

    public bool IsBusy => Stage is InstallStage.Inspecting or InstallStage.Installing;

    public bool CanInstall => Stage == InstallStage.Confirm;

    public PackageDetails? Details
    {
        get => _details;
        private set
        {
            if (SetProperty(ref _details, value))
            {
                OnPropertyChanged(nameof(HasDetails));
                OnPropertyChanged(nameof(Label));
                OnPropertyChanged(nameof(VersionText));
                OnPropertyChanged(nameof(SignerText));
                OnPropertyChanged(nameof(IconPath));
                OnPropertyChanged(nameof(ActionText));
                OnPropertyChanged(nameof(PermissionList));
                OnPropertyChanged(nameof(DeletesData));
                OnPropertyChanged(nameof(NewerDataText));
            }
        }
    }

    public bool HasDetails => Details is not null;

    public string Label => Details is { } d && !string.IsNullOrWhiteSpace(d.Label) ? d.Label : Details?.Package ?? FileName;

    public string VersionText => Details is { } d
        ? d.InstalledVersionCode == 0
            ? _strings.Format("InstallVersionNew", Ltr(d.VersionName), d.VersionCode)
            : _strings.Format("InstallVersionUpdate", Ltr(d.VersionName), d.VersionCode, d.InstalledVersionCode)
        : string.Empty;

    /// <summary>The signing certificate's SHA-256 in groups of four, so it can be compared by eye.</summary>
    public string SignerText => Details is { SignerSha256.Length: > 0 } d
        ? _strings.Format("InstallSigner", Ltr(FormatFingerprint(d.SignerSha256)), d.SignatureScheme == 31 ? "3.1" : d.SignatureScheme.ToString(System.Globalization.CultureInfo.InvariantCulture))
        : string.Empty;

    public string IconPath => Details?.IconPngPath ?? string.Empty;

    /// <summary>
    /// The user kept the app's data when it was removed, and it is of a newer
    /// version: confirming the install deletes it, which
    /// <see cref="NewerDataText"/> and <see cref="ActionText"/> say.
    /// </summary>
    public bool DeletesData => Details is { HasNewerData: true };

    /// <summary>Why the kept data has to be deleted, and what to do instead; empty when it need not be.</summary>
    public string NewerDataText => Details is { HasNewerData: true } d ? NewerData(_strings, d.VersionName, d.VersionCode, d.NewerDataVersionName, d.NewerDataVersionCode) : string.Empty;

    /// <summary>The same words for an install the user starts and one an app asks for.</summary>
    internal static string NewerData(IStrings strings, string version, ulong code, string dataVersion, ulong dataCode)
    {
        var invariant = System.Globalization.CultureInfo.InvariantCulture;
        // Two versions of one name are told apart by their codes.
        var names = version.Length > 0 && dataVersion.Length > 0 && version != dataVersion;
        return strings.Format(
            "InstallNewerDataMessage",
            Ltr(names ? dataVersion : dataCode.ToString(invariant)),
            Ltr(names ? version : code.ToString(invariant)));
    }

    /// <summary>"Install", "Update" or "Delete the data and install".</summary>
    public string ActionText => _strings.Get(DeletesData ? "InstallActionDeleteData" : Details is { InstalledVersionCode: > 0 } ? "InstallActionUpdate" : "InstallActionInstall");

    public IReadOnlyList<PermissionItem> PermissionList => Details is { } d ? Permissions.Describe(d.Permissions, _strings, d.Package) : [];

    /// <summary>
    /// The choice about links in the browser (ADR 0199) is shown: the app has
    /// schemes of its own and the user has not chosen for it before.
    /// </summary>
    public bool AsksLinks
    {
        get => _asksLinks;
        private set => SetProperty(ref _asksLinks, value);
    }

    /// <summary>Whether links in the browser may open the app; kept in sysd when the install succeeds.</summary>
    public bool OpensLinks
    {
        get => _opensLinks;
        set => SetProperty(ref _opensLinks, value);
    }

    /// <summary>
    /// The choice about a shortcut on the desktop (ADR 0243) is shown: for a
    /// first install. An update leaves the desktop as the user has it.
    /// </summary>
    public bool AsksDesktop => Details is { InstalledVersionCode: 0 };

    /// <summary>Whether to put a shortcut on the desktop when the install succeeds; not unless the user asks.</summary>
    public bool AddsToDesktop
    {
        get => _addsToDesktop;
        set => SetProperty(ref _addsToDesktop, value);
    }

    /// <summary>The schemes the choice is about.</summary>
    public string LinksText => Details is { Links.Count: > 0 } d ? FormatSchemes(d.Links) : string.Empty;

    /// <summary>Scheme names for a line of text: the first ones, each readable in a right-to-left line.</summary>
    public static string FormatSchemes(IReadOnlyList<string> schemes)
    {
        const int shown = 4;
        var text = string.Join(", ", schemes.Take(shown).Select(s => Ltr(s.Length > 60 ? s[..57] + "..." : s)));
        return schemes.Count > shown ? text + " ..." : text;
    }

    public InstallOutcome? Outcome
    {
        get => _outcome;
        private set => SetProperty(ref _outcome, value);
    }

    /// <summary>sysd was told to install and its answer did not come (a broken connection, a timeout): it may still be installing.</summary>
    public bool IsOutcomeUnknown { get; private set; }

    public UserMessage? Problem
    {
        get => _problem;
        private set
        {
            if (SetProperty(ref _problem, value))
            {
                OnPropertyChanged(nameof(HasProblem));
            }
        }
    }

    public bool HasProblem => Problem is not null;

    /// <summary>
    /// Why Google's own services cannot work as an app, and microG in their
    /// place (<see cref="GoogleServicesHint"/>), or null for any other app.
    /// It stays after the install; the user may install them all the same.
    /// </summary>
    public string? GoogleHint
    {
        get => _googleHint;
        private set
        {
            if (SetProperty(ref _googleHint, value))
            {
                OnPropertyChanged(nameof(HasGoogleHint));
            }
        }
    }

    public bool HasGoogleHint => GoogleHint is not null;

    /// <summary>The latest progress report of a running install; null before the first and with an older sysd.</summary>
    public InstallProgress? Progress
    {
        get => _progress;
        private set
        {
            if (SetProperty(ref _progress, value))
            {
                OnProgressChanged();
            }
        }
    }

    /// <summary>
    /// The fraction of the current step that is done (0 to 1), or null when the
    /// step reports none (one APK's signature check, dex2oat, the registration,
    /// an older sysd): then the bar runs without a fraction.
    /// </summary>
    public double? ProgressFraction => Stage == InstallStage.Installing && Progress is { Total: > 0 } p
        ? Math.Min(1.0, (double)p.Done / p.Total)
        : null;

    public bool IsProgressIndeterminate => ProgressFraction is null;

    /// <summary>The step sysd is at, with its percentage when it reports one; empty before the first report.</summary>
    public string ProgressText
    {
        get
        {
            if (Stage != InstallStage.Installing)
            {
                return string.Empty;
            }

            if (_cancelling)
            {
                return _strings.Get("InstallCancelling");
            }

            if (Progress is not { } p)
            {
                return string.Empty;
            }

            var step = _strings.Get(p.Stage switch
            {
                InstallProgressStage.Waiting => "InstallStepWaiting",
                InstallProgressStage.Copying => "InstallStepCopying",
                InstallProgressStage.Verifying => "InstallStepVerifying",
                InstallProgressStage.ExtractingLibraries => "InstallStepLibraries",
                InstallProgressStage.Compiling => "InstallStepCompiling",
                _ => "InstallStepRegistering",
            });
            var text = ProgressFraction is { } f
                ? _strings.Format("InstallStepPercent", step, (int)Math.Floor(f * 100))
                : step;
            return _cancelRefused ? text + " " + _strings.Get("InstallCancelTooLate") : text;
        }
    }

    /// <summary>True while the install runs and a cancel can still stop it.</summary>
    public bool CanCancel => Stage == InstallStage.Installing && !_legacy && !_cancelling && (Progress?.Cancellable ?? true);

    /// <summary>A cancel was sent and sysd is removing what the install wrote.</summary>
    public bool IsCancelling => _cancelling;

    private void OnProgressChanged()
    {
        OnPropertyChanged(nameof(ProgressFraction));
        OnPropertyChanged(nameof(IsProgressIndeterminate));
        OnPropertyChanged(nameof(ProgressText));
        OnPropertyChanged(nameof(CanCancel));
        OnPropertyChanged(nameof(IsCancelling));
    }

    public string StatusText => Stage switch
    {
        InstallStage.Inspecting => _strings.Format("InstallInspecting", FileName),
        InstallStage.Installing => _strings.Format("InstallInstalling", Label),
        InstallStage.Done when Outcome is { } o => DoneText(o),
        _ => string.Empty,
    };

    private static string Ltr(string text) => "\u2066" + text + "\u2069";

    public static string FormatFingerprint(string hex) =>
        string.Join(' ', Enumerable.Range(0, (hex.Length + 3) / 4).Select(i => hex.Substring(i * 4, Math.Min(4, hex.Length - (i * 4))).ToUpperInvariant()));

    public async Task InspectAsync()
    {
        Stage = InstallStage.Inspecting;
        Problem = null;
        var snapshot = await _service.CheckAsync();
        if (snapshot.State != ServiceState.Running)
        {
            Problem = ServiceMessages.For(snapshot, _strings);
            Stage = InstallStage.Failed;
            return;
        }

        var r = await _service.Client.InspectPackageAsync(FilePaths, _locale);
        if (r.IsOk && Expected is { } e
            && (r.Value!.Package != e.Package || !string.Equals(r.Value.SignerSha256, e.SignerSha256, StringComparison.OrdinalIgnoreCase)))
        {
            Problem = new UserMessage(_strings.Get("InstallFailedTitle"), _strings.Get("InstallNotExpected"));
            Stage = InstallStage.Failed;
            return;
        }

        if (r.IsOk)
        {
            Details = r.Value;
            AsksLinks = await HasLinksToAskAsync(r.Value!);
            GoogleHint = await GoogleServicesHint.ForInstallAsync(r.Value!, _service.Client, _strings);
            Stage = InstallStage.Confirm;
            return;
        }

        Fail(r);
    }

    private async Task<bool> HasLinksToAskAsync(PackageDetails d)
    {
        if (d.Links.Count == 0 || d.InstalledVersionCode == 0)
        {
            return d.Links.Count > 0;
        }

        // An update: the choice made before stays.
        var before = await _service.Client.GetAppLinksAsync(d.Package);
        return before.IsOk && before.Value!.Choice == LinkChoice.Undecided;
    }

    public async Task InstallAsync()
    {
        if (!CanInstall)
        {
            return;
        }

        Stage = InstallStage.Installing;
        var client = _service.Client;
        var begun = Details is { HasNewerData: true } d
            ? await client.BeginInstallDeletingDataAsync(FilePaths, d.NewerDataVersionCode)
            : await client.BeginInstallAsync(FilePaths);
        if (begun.IsUnsupported)
        {
            // An older sysd: one call, no steps, no cancel.
            _legacy = true;
            OnProgressChanged();
            var r = await client.InstallPackageAsync(FilePaths);
            if (r.IsOk)
            {
                await FinishAsync(r.Value!);
                return;
            }

            IsOutcomeUnknown = r.Outcome != SysdOutcome.ServiceError;
            Fail(r);
            return;
        }

        if (!begun.IsOk)
        {
            IsOutcomeUnknown = begun.Outcome != SysdOutcome.ServiceError;
            Fail(begun);
            return;
        }

        var id = begun.Value;
        _installId = id;
        if (_cancelRequested)
        {
            await SendCancelAsync(id);
        }

        uint after = 0;
        while (true)
        {
            var r = await client.WaitInstallAsync(id, after, WaitMs);
            if (!r.IsOk)
            {
                if (r.ErrorCode == SysdErrorCode.Cancelled)
                {
                    _cancelling = false;
                    Stage = InstallStage.Cancelled;
                    return;
                }

                _cancelling = false;
                IsOutcomeUnknown = r.Outcome != SysdOutcome.ServiceError;
                Fail(r);
                return;
            }

            switch (r.Value)
            {
                case SysdResponse.Progress { Value: var p }:
                    after = p.Sequence;
                    Progress = p;
                    break;
                case SysdResponse.Installed { Value: var o }:
                    _cancelling = false;
                    await FinishAsync(o);
                    return;
            }
        }
    }

    /// <summary>
    /// Stops the running install: sysd stops at its next check (between file
    /// chunks, or by ending dex2oat) and removes everything the install wrote;
    /// the stage then becomes <see cref="InstallStage.Cancelled"/>. Once sysd
    /// registers the package the install can no longer be stopped and ends as
    /// usual.
    /// </summary>
    public async Task CancelAsync()
    {
        if (!CanCancel)
        {
            return;
        }

        _cancelling = true;
        OnProgressChanged();
        if (_installId is not { } id)
        {
            // BeginInstall has not answered yet: the cancel goes out with its answer.
            _cancelRequested = true;
            return;
        }

        await SendCancelAsync(id);
    }

    private async Task SendCancelAsync(ulong id)
    {
        var r = await _service.Client.CancelInstallAsync(id);
        if (r.IsOk && !r.Value && Stage == InstallStage.Installing)
        {
            // Too late: the package is being registered; the install finishes.
            _cancelling = false;
            _cancelRefused = true;
            OnProgressChanged();
        }
    }

    private async Task FinishAsync(InstallOutcome o)
    {
        if (AsksLinks)
        {
            var r = await _service.Client.SetAppLinksAsync(o.Package, OpensLinks ? LinkChoice.On : LinkChoice.Off);
            _linksFailed = OpensLinks && !r.IsOk;
        }

        if (AsksDesktop && AddsToDesktop)
        {
            var r = await _service.Client.SetDesktopShortcutAsync(o.Package, true);
            _desktopFailed = r is not { IsOk: true, Value.Present: true };
        }

        Outcome = o;
        Stage = InstallStage.Done;
        OnPropertyChanged(nameof(StatusText));
    }

    private void Fail<T>(SysdResult<T> r)
    {
        if (r.IsUnsupported)
        {
            Problem = new UserMessage(_strings.Get("InstallUnavailableTitle"), _strings.Format("InstallUnavailableMessage", FileName));
            Stage = InstallStage.Unavailable;
            return;
        }

        Problem = r.Outcome == SysdOutcome.ServiceError && r.ErrorCode is { } code
            ? new UserMessage(_strings.Get("InstallFailedTitle"), ServiceMessages.ForError(code, _strings))
            : ServiceMessages.ForResult(r, _service.Host.IsInstalled, _strings);
        Stage = InstallStage.Failed;
    }

    private string DoneText(InstallOutcome o)
    {
        var done = _strings.Format(o.Updated ? "InstallDoneUpdated" : "InstallDoneInstalled", Label);
        if (_linksFailed)
        {
            done += " " + _strings.Get("InstallLinksFailed");
        }

        if (_desktopFailed)
        {
            done += " " + _strings.Get("InstallDesktopFailed");
        }

        return o.Compile switch
        {
            CompileStatus.Compiled or CompileStatus.NoCode => done,
            CompileStatus.Unavailable => done + " " + _strings.Get("InstallCompileUnavailable"),
            _ => done + " " + _strings.Get("InstallCompileFailed"),
        };
    }
}
