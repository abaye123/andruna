using Andruna.Manager.Core.Sysd;

namespace Andruna.Manager.Tests;

/// <summary>
/// Test-only stand-in for sysd's Google account state (ADR 0181): answers the
/// Google account requests as sysd does, through <see cref="FakeSysd"/>. A
/// wait blocks until the state changes or its timeout ends;
/// <see cref="Dispose"/> releases every wait.
/// </summary>
internal sealed class FakeGoogleAccount : IDisposable
{
    private readonly object _lock = new();
    private GoogleAccountState _state;
    private bool _closed;

    public FakeGoogleAccount(GoogleAccountState? start = null)
    {
        // As a fresh install: microG on, no account (ADR 0182).
        _state = start ?? new GoogleAccountState(1, GoogleTier.MicroG, GoogleSignInState.Idle, GoogleSignInOutcome.None, string.Empty, null, string.Empty);
    }

    /// <summary>A state where the user turned microG off, without an account.</summary>
    public static GoogleAccountState Off() =>
        new(1, GoogleTier.None, GoogleSignInState.Idle, GoogleSignInOutcome.None, string.Empty, null, string.Empty);

    /// <summary>A state with an account signed in.</summary>
    public static GoogleAccountState SignedIn(string email) =>
        new(5, GoogleTier.MicroG, GoogleSignInState.Idle, GoogleSignInOutcome.SignedIn, email, null, string.Empty);

    /// <summary>When set, a sign-in ends at once as unavailable with this reason.</summary>
    public string? UnavailableReason { get; set; }

    public GoogleAccountState State
    {
        get
        {
            lock (_lock)
            {
                return _state;
            }
        }
    }

    /// <summary>A change, as sysd makes it: the sequence number goes up and every wait returns.</summary>
    public GoogleAccountState Change(Func<GoogleAccountState, GoogleAccountState> change)
    {
        lock (_lock)
        {
            _state = change(_state) with { Sequence = _state.Sequence + 1 };
            Monitor.PulseAll(_lock);
            return _state;
        }
    }

    /// <summary>The user finished signing in on Google's page.</summary>
    public void FinishSignIn(string email) => Change(s => s with
    {
        Tier = GoogleTier.MicroG,
        SignIn = GoogleSignInState.Idle,
        Outcome = GoogleSignInOutcome.SignedIn,
        Email = email,
        Message = string.Empty,
    });

    /// <summary>The sign-in failed.</summary>
    public void FailSignIn(string reason, GoogleSignInOutcome outcome = GoogleSignInOutcome.Failed) => Change(s => s with
    {
        SignIn = GoogleSignInState.Idle,
        Outcome = outcome,
        Message = reason,
    });

    /// <summary>The answer to a Google account request, or null for any other request.</summary>
    public byte[]? Answer(uint id, SysdRequest req)
    {
        GoogleAccountState s;
        switch (req.Kind)
        {
            case SysdWire.Kind.GetGoogleAccount:
                s = State;
                break;
            case SysdWire.Kind.BeginGoogleSignIn:
                s = Change(st => UnavailableReason is { } reason
                    ? st with { SignIn = GoogleSignInState.Idle, Outcome = GoogleSignInOutcome.Unavailable, Message = reason }
                    : st with { SignIn = GoogleSignInState.Running, Message = string.Empty });
                break;
            case SysdWire.Kind.CancelGoogleSignIn:
                s = Change(st => st with { SignIn = GoogleSignInState.Idle, Outcome = GoogleSignInOutcome.Cancelled, Message = string.Empty });
                break;
            case SysdWire.Kind.GoogleSignOut:
                s = Change(st => st with { Email = string.Empty, Avatar = null, Message = string.Empty });
                break;
            case SysdWire.Kind.SetGoogleTier:
                s = Change(st => st.SigningIn && req.Tier == GoogleTier.None
                    ? st with { Tier = req.Tier, SignIn = GoogleSignInState.Idle, Outcome = GoogleSignInOutcome.Cancelled, Message = string.Empty }
                    : st with { Tier = req.Tier });
                break;
            case SysdWire.Kind.WaitGoogleAccount:
                var deadline = DateTime.UtcNow + TimeSpan.FromMilliseconds(req.TimeoutMs);
                lock (_lock)
                {
                    while (!_closed && _state.Sequence <= req.Sequence && DateTime.UtcNow < deadline)
                    {
                        Monitor.Wait(_lock, Math.Max(1, (int)(deadline - DateTime.UtcNow).TotalMilliseconds));
                    }

                    s = _state;
                }

                break;
            default:
                return null;
        }

        return TestWire.Encode(new SysdResponse.GoogleAccount(s), id);
    }

    public void Dispose()
    {
        lock (_lock)
        {
            _closed = true;
            Monitor.PulseAll(_lock);
        }
    }
}
