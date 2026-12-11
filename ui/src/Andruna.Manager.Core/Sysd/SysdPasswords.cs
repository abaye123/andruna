namespace Andruna.Manager.Core.Sysd;

/// <summary>Whose a saved sign-in is now (crates/andruna-ipc, proto/passwords.rs).</summary>
public enum PasswordApp : byte
{
    /// <summary>The installed app, with the same signature.</summary>
    Installed = 0,

    NotInstalled = 1,

    /// <summary>An app of that name is installed, signed by someone else: it is not offered the sign-in.</summary>
    OtherSigner = 2,
}

/// <summary>The app a saved sign-in, or a "never for this app", belongs to.</summary>
public sealed record PasswordOwner(ulong Id, string Package, string Label, string IconPngPath, PasswordApp App);

/// <summary>One saved sign-in, without its password; the user name is not in its text (logs, reports).</summary>
public sealed record SavedSignIn(PasswordOwner Owner, string User, ulong UpdatedMs)
{
    public override string ToString() => $"SavedSignIn {{ {Owner} }}";
}

/// <summary>What the passwords page shows (ListPasswords, 0x80D0).</summary>
public sealed record PasswordList(bool Enabled, byte Hello, IReadOnlyList<SavedSignIn> Entries, IReadOnlyList<PasswordOwner> Never)
{
    /// <summary>Windows Hello can verify the user (andruna_ipc::broker::hello::AVAILABLE).</summary>
    public bool HelloAvailable => Hello == 0;

    public bool Equals(PasswordList? other) => other is not null && (Enabled, Hello) == (other.Enabled, other.Hello) &&
        Entries.SequenceEqual(other.Entries) && Never.SequenceEqual(other.Never);

    public override int GetHashCode() => Entries.Count;
}

/// <summary>
/// How showing or copying a password ended: the password (empty for a copy),
/// or Windows Hello's outcome when the user was not verified.
/// </summary>
public sealed record PasswordAnswer(string? Password, byte Outcome)
{
    /// <summary>The user closed Windows Hello's dialog.</summary>
    public const byte Canceled = 6;

    public bool Verified => Password is not null;

    public override string ToString() => $"PasswordAnswer {{ Verified = {Verified}, Outcome = {Outcome} }}";
}

/// <summary>What a saved password request carries (0x00D0..=0x00D6); its text says nothing of it.</summary>
public sealed class PasswordArguments
{
    public bool Enabled { get; init; }

    /// <summary>The entry; the entries of a deletion.</summary>
    public IReadOnlyList<ulong> Ids { get; init; } = [];

    /// <summary>The window Windows Hello's dialog belongs to.</summary>
    public ulong Window { get; init; }

    public string User { get; init; } = string.Empty;

    /// <summary>The new password, or null to keep it.</summary>
    public string? Password { get; init; }

    public override string ToString() => "PasswordArguments";
}

/// <summary>The calls of the passwords page (ADR 0208).</summary>
public interface IPasswordClient
{
    /// <summary>The saved sign-ins without passwords, the "never" list and the switch.</summary>
    Task<SysdResult<PasswordList>> ListPasswordsAsync(string locale, CancellationToken ct = default);

    /// <summary>Turns the whole feature on or off; what is saved stays.</summary>
    Task<SysdResult<bool>> SetPasswordsEnabledAsync(bool enabled, CancellationToken ct = default);

    /// <summary>The password, once Windows Hello verified the user over <paramref name="window"/>.</summary>
    Task<SysdResult<PasswordAnswer>> RevealPasswordAsync(ulong id, nint window, CancellationToken ct = default);

    /// <summary>The same, onto the clipboard for a minute; the password does not come here.</summary>
    Task<SysdResult<PasswordAnswer>> CopyPasswordAsync(ulong id, nint window, CancellationToken ct = default);

    /// <summary>Changes the user name, and the password unless it is null.</summary>
    Task<SysdResult<bool>> EditPasswordAsync(ulong id, string user, string? password, CancellationToken ct = default);

    Task<SysdResult<bool>> DeletePasswordsAsync(IReadOnlyList<ulong> ids, CancellationToken ct = default);

    /// <summary>Takes an app off the "never" list.</summary>
    Task<SysdResult<bool>> AllowSavingAsync(ulong id, CancellationToken ct = default);
}
