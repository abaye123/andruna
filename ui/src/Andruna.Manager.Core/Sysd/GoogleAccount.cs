namespace Andruna.Manager.Core.Sysd;

/// <summary>The Google services tier (docs/spec/07-google-services.md).</summary>
public enum GoogleTier : byte
{
    /// <summary>No Google services: apps see them missing, as on a device without them. Only by the user's choice.</summary>
    None = 0,

    /// <summary>microG, the default, with or without a Google account (ADR 0182).</summary>
    MicroG = 1,
}

/// <summary>Where a sign-in is.</summary>
public enum GoogleSignInState : byte
{
    /// <summary>No sign-in runs.</summary>
    Idle = 0,

    /// <summary>Google's sign-in page is open; the user types into it.</summary>
    Running = 1,
}

/// <summary>How the last sign-in ended.</summary>
public enum GoogleSignInOutcome : byte
{
    /// <summary>No sign-in ended since sysd started.</summary>
    None = 0,

    /// <summary>The account was added; microG is on.</summary>
    SignedIn = 1,

    /// <summary>The user closed the page or cancelled; the tier is unchanged.</summary>
    Cancelled = 2,

    /// <summary>The sign-in failed; the message says why.</summary>
    Failed = 3,

    /// <summary>Sign-in is not available (microG is not installed, or the page cannot be shown); the message says which.</summary>
    Unavailable = 4,

    /// <summary>WebView2 could not show a page; the message is its error.</summary>
    NoWebView = 5,

    /// <summary>Google's servers did not answer microG in time.</summary>
    NoAnswer = 6,

    /// <summary>Google's page did not load; the message is the error.</summary>
    PageNotLoaded = 7,

    /// <summary>A page loaded, but not Google's sign-in: what a filter or a network's login page puts in its place.</summary>
    PageNotShown = 8,
}

/// <summary>
/// Body of the GoogleAccount response (0x8080): the account and tier as sysd
/// keeps them (ADR 0181). It never carries a token or a password: only the
/// account's e-mail address and picture. <see cref="Sequence"/> increases
/// with every change; <see cref="Message"/> is sysd's English reason for a
/// failed or unavailable sign-in.
/// </summary>
public sealed record GoogleAccountState(
    uint Sequence,
    GoogleTier Tier,
    GoogleSignInState SignIn,
    GoogleSignInOutcome Outcome,
    string Email,
    PngImage? Avatar,
    string Message)
{
    /// <summary>An account is signed in.</summary>
    public bool SignedIn => !string.IsNullOrEmpty(Email);

    /// <summary>Google's sign-in page is open.</summary>
    public bool SigningIn => SignIn == GoogleSignInState.Running;
}

/// <summary>
/// The Google account calls of the management app (0x0080..=0x0085). A sysd
/// without them answers <see cref="SysdErrorCode.UnknownRequest"/>; an app
/// process gets <see cref="SysdErrorCode.NotPermitted"/>.
/// </summary>
public interface IGoogleAccountClient
{
    /// <summary>The account and tier (GetGoogleAccount, 0x0080).</summary>
    Task<SysdResult<GoogleAccountState>> GetGoogleAccountAsync(CancellationToken ct = default);

    /// <summary>
    /// Opens Google's sign-in page (BeginGoogleSignIn, 0x0081). Answers at
    /// once: running, or why it cannot start; the end comes through
    /// <see cref="WaitGoogleAccountAsync"/>.
    /// </summary>
    Task<SysdResult<GoogleAccountState>> BeginGoogleSignInAsync(CancellationToken ct = default);

    /// <summary>Closes the running sign-in; it ends as cancelled (CancelGoogleSignIn, 0x0082).</summary>
    Task<SysdResult<GoogleAccountState>> CancelGoogleSignInAsync(CancellationToken ct = default);

    /// <summary>Removes the account, its tokens and microG's check-in state; microG stays as the user chose it (GoogleSignOut, 0x0083).</summary>
    Task<SysdResult<GoogleAccountState>> GoogleSignOutAsync(CancellationToken ct = default);

    /// <summary>
    /// The user's choice of what runs (SetGoogleTier, 0x0085, ADR 0182):
    /// microG or no Google services, applied at once. Turning microG off
    /// cancels a running sign-in and keeps a signed-in account.
    /// </summary>
    Task<SysdResult<GoogleAccountState>> SetGoogleTierAsync(GoogleTier tier, CancellationToken ct = default);

    /// <summary>
    /// The state once its sequence number is past <paramref name="after"/>,
    /// or as it is after <paramref name="timeoutMs"/> (at most
    /// <see cref="MaxWaitMs"/>; WaitGoogleAccount, 0x0084).
    /// </summary>
    Task<SysdResult<GoogleAccountState>> WaitGoogleAccountAsync(uint after, uint timeoutMs, CancellationToken ct = default);

    /// <summary>The longest wait sysd accepts.</summary>
    const uint MaxWaitMs = 30_000;
}
