using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Mvvm;
using Andruna.Manager.Core.Platform;
using Andruna.Manager.Core.Sysd;

namespace Andruna.Manager.Core.ViewModels;

/// <summary>
/// The Google page (M-4, docs/spec/07-google-services.md): the user's choice
/// of what runs (microG by default, or no Google services: ADR 0182), sign-in
/// and sign-out through sysd (ADR 0180, ADR 0181), and what no tier offers.
/// Everything shown comes from sysd's GoogleAccount answers; the page never
/// sees a token or a password. Commands go over <c>commands</c>; the long
/// poll that keeps the page current runs on a connection of its own
/// (<c>watch</c>), so a command never waits behind it.
/// </summary>
public sealed class GoogleViewModel : ObservableObject
{
    /// <summary>microG's package: it takes the name of Google's services so apps find it.</summary>
    public const string MicroGPackage = "com.google.android.gms";

    /// <summary>The package microG's Companion installs, the name of Google's Play Store.</summary>
    public const string CompanionPackage = "com.android.vending";

    /// <summary>How long the page waits before it asks again when sysd did not answer.</summary>
    public static readonly TimeSpan RetryDelay = TimeSpan.FromSeconds(2);

    private readonly IGoogleAccountClient _commands;
    private readonly IGoogleAccountClient _watch;
    private readonly IStrings _strings;
    private readonly IAppLauncher _launcher;
    private readonly ServiceConnection? _service;
    private readonly ISysdClient? _packages;
    private string? _otherServices;
    private readonly object _gate = new();
    private GoogleAccountState? _state;
    private bool _available = true;
    private bool _busy;
    private bool _awaitingOutcome;
    private bool _serviceProblem;
    private uint _watchSequence;
    private string? _problemTitle;
    private string? _problemMessage;
    private string? _notice;

    /// <param name="service">When given, checked (and sysd started) before the first request.</param>
    /// <param name="packages">When given, asked for another build of microG's packages.</param>
    public GoogleViewModel(IGoogleAccountClient commands, IGoogleAccountClient watch, IStrings strings, IAppLauncher launcher, ServiceConnection? service = null, ISysdClient? packages = null)
    {
        _commands = commands;
        _watch = watch;
        _strings = strings;
        _launcher = launcher;
        _service = service;
        _packages = packages;
    }

    /// <summary>
    /// A package the user installed under the name of one of microG's, such
    /// as Google's own services, or null. microG cannot be installed beside
    /// it, and it does not work as an ordinary app. microG's own packages
    /// are part of Andruna and not in ListPackageInfo (they are in ListPackages).
    /// </summary>
    public string? OtherServicesPackage
    {
        get => _otherServices;
        private set
        {
            if (SetProperty(ref _otherServices, value))
            {
                OnPropertyChanged(nameof(HasOtherServices));
            }
        }
    }

    public bool HasOtherServices => OtherServicesPackage is not null;

    /// <summary>Looks for <see cref="OtherServicesPackage"/>; what sysd does not answer changes nothing.</summary>
    private async Task FindOtherServicesAsync(CancellationToken ct)
    {
        if (_packages is null)
        {
            return;
        }

        var r = await _packages.ListPackageInfoAsync(string.Empty, ct);
        if (r.IsOk)
        {
            OtherServicesPackage = r.Value!.Select(p => p.Package)
                .Where(n => n is MicroGPackage or CompanionPackage)
                .OrderByDescending(n => n == MicroGPackage)
                .FirstOrDefault();
        }
    }

    /// <summary>The state sysd reported last, or null before its first answer.</summary>
    public GoogleAccountState? State => _state;

    /// <summary>sysd answered at least once.</summary>
    public bool IsLoaded => _state is not null;

    public GoogleTier Tier => _state?.Tier ?? GoogleTier.None;

    public bool IsMicroG => Tier == GoogleTier.MicroG;

    /// <summary>The "No Google services" choice is the one sysd reports.</summary>
    public bool IsNone => IsLoaded && Tier == GoogleTier.None;

    /// <summary>The user may change what runs: sysd answers and no command is pending.</summary>
    public bool CanChooseTier => IsLoaded && _available && !_busy;

    /// <summary>"No Google services" or "microG".</summary>
    public string TierTitle => _strings.Get(IsMicroG ? "GoogleTierMicroGTitle" : "GoogleTierNoneTitle");

    /// <summary>What the tier gives, in plain words.</summary>
    public string TierDescription => _strings.Get(IsMicroG ? "GoogleTierMicroGDescription" : "GoogleTierNoneDescription");

    public bool IsSignedIn => _state?.SignedIn == true;

    public bool IsSigningIn => _state?.SigningIn == true;

    public string Email => _state?.Email ?? string.Empty;

    /// <summary>"Signed in as ..." with the account's address.</summary>
    public string AccountText => IsSignedIn ? _strings.Format("GoogleSignedInAsFormat", Email) : string.Empty;

    /// <summary>The sign-in card shows: no account and no sign-in running.</summary>
    public bool ShowSignIn => IsLoaded && !IsSignedIn && !IsSigningIn;

    /// <summary>The account card shows.</summary>
    public bool ShowAccount => IsSignedIn && !IsSigningIn;

    public bool CanSignIn => ShowSignIn && _available && !_busy;

    public bool CanCancelSignIn => IsSigningIn && !_busy;

    public bool CanSignOut => ShowAccount && _available && !_busy;

    /// <summary>The title of what went wrong, or null.</summary>
    public string? ProblemTitle
    {
        get => _problemTitle;
        private set => SetProperty(ref _problemTitle, value);
    }

    /// <summary>What went wrong and what to do, or null.</summary>
    public string? ProblemMessage
    {
        get => _problemMessage;
        private set
        {
            if (SetProperty(ref _problemMessage, value))
            {
                OnPropertyChanged(nameof(HasProblem));
            }
        }
    }

    public bool HasProblem => ProblemMessage is not null;

    /// <summary>A note that is not an error (the sign-in was cancelled), or null.</summary>
    public string? Notice
    {
        get => _notice;
        private set
        {
            if (SetProperty(ref _notice, value))
            {
                OnPropertyChanged(nameof(HasNotice));
            }
        }
    }

    public bool HasNotice => Notice is not null;

    /// <summary>
    /// Keeps the page current while it is shown: the state, then a long poll
    /// (WaitGoogleAccount) for every change, such as the end of a sign-in the
    /// user finishes on Google's page. Asks again after
    /// <see cref="RetryDelay"/> when sysd does not answer; stops for good when
    /// sysd does not know the requests. Runs until <paramref name="ct"/> is
    /// cancelled; the properties change on the caller's context.
    /// </summary>
    public async Task WatchAsync(CancellationToken ct)
    {
        try
        {
            if (_service is not null)
            {
                await _service.CheckAsync(ct);
            }

            await FindOtherServicesAsync(ct);
            var r = await _watch.GetGoogleAccountAsync(ct);
            while (true)
            {
                if (!r.IsOk)
                {
                    ShowFailure(r);
                    if (r.IsUnsupported)
                    {
                        return;
                    }

                    await Task.Delay(RetryDelay, ct);
                    r = await _watch.GetGoogleAccountAsync(ct);
                    continue;
                }

                // The watch reads the changes in order. A sequence number
                // below its last one means sysd restarted and counts anew;
                // otherwise an answer older than a command's is dropped.
                var value = r.Value!;
                Apply(value, force: value.Sequence < _watchSequence);
                _watchSequence = value.Sequence;
                r = await _watch.WaitGoogleAccountAsync(value.Sequence, IGoogleAccountClient.MaxWaitMs, ct);
            }
        }
        catch (OperationCanceledException) when (ct.IsCancellationRequested)
        {
        }
    }

    /// <summary>Opens Google's sign-in page (sysd shows it); the end arrives through the watch.</summary>
    public async Task SignInAsync()
    {
        if (!CanSignIn)
        {
            return;
        }

        Notice = null;
        ClearProblem();
        _awaitingOutcome = true;
        await RunAsync(() => _commands.BeginGoogleSignInAsync());
    }

    /// <summary>Closes Google's sign-in page; the sign-in ends as cancelled.</summary>
    public Task CancelSignInAsync() => CanCancelSignIn ? RunAsync(() => _commands.CancelGoogleSignInAsync()) : Task.CompletedTask;

    /// <summary>Removes the account from Andruna; microG stays as the user chose it.</summary>
    public async Task SignOutAsync()
    {
        if (!CanSignOut)
        {
            return;
        }

        Notice = null;
        ClearProblem();
        await RunAsync(() => _commands.GoogleSignOutAsync());
    }

    /// <summary>
    /// The user's choice of what runs: microG or no Google services. sysd
    /// applies it at once (the packages are shown or hidden, microG stops
    /// when turned off) and keeps it.
    /// </summary>
    public async Task SetTierAsync(GoogleTier tier)
    {
        if (!CanChooseTier || tier == Tier)
        {
            return;
        }

        Notice = null;
        ClearProblem();
        await RunAsync(() => _commands.SetGoogleTierAsync(tier));
    }

    /// <summary>Opens microG's own settings, as a Start menu shortcut opens an app.</summary>
    public void OpenMicroGSettings()
    {
        if (_launcher.TryOpen(MicroGPackage, null, out var error))
        {
            return;
        }

        ProblemTitle = _strings.Get("GoogleOpenMicroGFailedTitle");
        ProblemMessage = _strings.Format("GoogleOpenMicroGFailedFormat", error ?? string.Empty);
    }

    private async Task RunAsync(Func<Task<SysdResult<GoogleAccountState>>> call)
    {
        SetBusy(true);
        try
        {
            var r = await call();
            if (r.IsOk)
            {
                Apply(r.Value!, force: false);
            }
            else
            {
                _awaitingOutcome = false;
                ShowFailure(r);
            }
        }
        finally
        {
            SetBusy(false);
        }
    }

    /// <summary>
    /// Shows <paramref name="next"/>. A command's answer older than what the
    /// watch already showed is dropped (<paramref name="force"/> false).
    /// </summary>
    private void Apply(GoogleAccountState next, bool force)
    {
        // On the page everything runs on the UI thread; without a
        // synchronization context the watch and a command may answer at once.
        lock (_gate)
        {
            ApplyLocked(next, force);
        }
    }

    private void ApplyLocked(GoogleAccountState next, bool force)
    {
        if (!force && _state is not null && next.Sequence < _state.Sequence)
        {
            return;
        }

        _state = next;
        _available = true;

        // sysd answers again: the problem reaching it is over.
        if (_serviceProblem)
        {
            ClearProblem();
        }

        if (next.SigningIn)
        {
            _awaitingOutcome = true;
        }
        else if (_awaitingOutcome)
        {
            _awaitingOutcome = false;
            ShowOutcome(next);
        }

        OnPropertyChanged(string.Empty);
    }

    /// <summary>How a sign-in the user started ended.</summary>
    private void ShowOutcome(GoogleAccountState s)
    {
        switch (s.Outcome)
        {
            case GoogleSignInOutcome.SignedIn:
                Notice = null;
                ClearProblem();
                break;
            case GoogleSignInOutcome.Cancelled:
                Notice = _strings.Get("GoogleSignInCancelled");
                break;
            case GoogleSignInOutcome.Unavailable:
                ProblemTitle = _strings.Get("GoogleSignInUnavailableTitle");
                ProblemMessage = Reason("GoogleSignInUnavailableMessage", s.Message);
                break;
            case GoogleSignInOutcome.Failed:
                ProblemTitle = _strings.Get("GoogleSignInFailedTitle");
                ProblemMessage = Reason("GoogleSignInFailedMessage", s.Message);
                break;
            case GoogleSignInOutcome.NoWebView:
                ProblemTitle = _strings.Get("GoogleSignInFailedTitle");
                ProblemMessage = Reason("GoogleSignInNoWebViewMessage", s.Message);
                break;
            case GoogleSignInOutcome.NoAnswer:
                ProblemTitle = _strings.Get("GoogleSignInFailedTitle");
                ProblemMessage = Reason("GoogleSignInNoAnswerMessage", s.Message);
                break;
            case GoogleSignInOutcome.PageNotLoaded:
                ProblemTitle = _strings.Get("GoogleSignInFailedTitle");
                ProblemMessage = Reason("GoogleSignInPageNotLoadedMessage", s.Message);
                break;
            case GoogleSignInOutcome.PageNotShown:
                ProblemTitle = _strings.Get("GoogleSignInFailedTitle");
                ProblemMessage = Reason("GoogleSignInPageNotShownMessage", s.Message);
                break;
        }
    }

    /// <summary>The sentence, and sysd's own reason (English) when it gave one.</summary>
    private string Reason(string key, string message) => string.IsNullOrEmpty(message)
        ? _strings.Get(key)
        : _strings.Format("GoogleReasonFormat", _strings.Get(key), message);

    private void ShowFailure<T>(SysdResult<T> r)
    {
        if (r.IsUnsupported)
        {
            // A sysd without the Google account requests: nothing on the page can work.
            _available = false;
            ProblemTitle = _strings.Get("GoogleNotSupportedTitle");
            ProblemMessage = _strings.Get("GoogleNotSupportedMessage");
        }
        else
        {
            var m = ServiceMessages.ForResult(r, _service?.Host.IsInstalled ?? true, _strings);
            ProblemTitle = m.Title;
            ProblemMessage = m.Message;
            _serviceProblem = true;
        }

        OnPropertyChanged(string.Empty);
    }

    private void ClearProblem()
    {
        ProblemTitle = null;
        ProblemMessage = null;
        _serviceProblem = false;
    }

    private void SetBusy(bool busy)
    {
        _busy = busy;
        OnPropertyChanged(nameof(CanSignIn));
        OnPropertyChanged(nameof(CanCancelSignIn));
        OnPropertyChanged(nameof(CanSignOut));
        OnPropertyChanged(nameof(CanChooseTier));
    }
}
