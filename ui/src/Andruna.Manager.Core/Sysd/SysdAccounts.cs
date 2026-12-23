namespace Andruna.Manager.Core.Sysd;

/// <summary>An account of the user, by its name and type; the name is not in its text (logs, reports).</summary>
public sealed record UserAccount(string Name, string Type)
{
    /// <summary>The type of Google accounts.</summary>
    public const string Google = "com.google";

    public override string ToString() => $"UserAccount {{ {Type} }}";
}

/// <summary>An app that has to do with an account.</summary>
public sealed record AccountApp(string Package, string Label, string IconPngPath);

/// <summary>An account: the app whose account it is (microG for Google's) and the other apps that see it.</summary>
public sealed record AccountEntry(UserAccount Account, AccountApp App, IReadOnlyList<AccountApp> SeenBy)
{
    public bool Equals(AccountEntry? other) => other is not null &&
        (Account, App) == (other.Account, other.App) && SeenBy.SequenceEqual(other.SeenBy);

    public override int GetHashCode() => Account.GetHashCode();
}

/// <summary>The calls of the accounts page (crates/andruna-ipc, proto/accounts.rs, ADR 0245).</summary>
public interface IAccountClient
{
    Task<SysdResult<IReadOnlyList<AccountEntry>>> ListAccountsAsync(string locale, CancellationToken ct = default);

    /// <summary>Removes the account with everything kept for it; the Google account is signed out.</summary>
    Task<SysdResult<bool>> RemoveAccountAsync(UserAccount account, CancellationToken ct = default);

    /// <summary>The app does not see the account any more.</summary>
    Task<SysdResult<bool>> HideAccountAsync(UserAccount account, string package, CancellationToken ct = default);
}
