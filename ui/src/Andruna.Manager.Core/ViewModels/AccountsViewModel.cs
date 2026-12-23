using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Mvvm;
using Andruna.Manager.Core.Sysd;

namespace Andruna.Manager.Core.ViewModels;

/// <summary>An app that sees an account, with a button that takes it back.</summary>
public sealed class AccountViewer(AccountRow account, AccountApp app)
{
    public AccountRow Account { get; } = account;

    public string Package { get; } = app.Package;

    public string Label { get; } = app.Label.Length > 0 ? app.Label : app.Package;

    public string IconPath { get; } = app.IconPngPath;
}

/// <summary>One account on the page.</summary>
public sealed class AccountRow
{
    internal AccountRow(AccountEntry entry, IStrings strings)
    {
        Account = entry.Account;
        AppLabel = IsGoogle ? strings.Get("AccountGoogle") : entry.App.Label.Length > 0 ? entry.App.Label : entry.App.Package;
        IconPath = entry.App.IconPngPath;
        SeenBy = entry.SeenBy.Select(a => new AccountViewer(this, a))
            .OrderBy(a => a.Label, StringComparer.CurrentCultureIgnoreCase).ToList();
    }

    public UserAccount Account { get; }

    public string Name => Account.Name;

    public bool IsGoogle => Account.Type == UserAccount.Google;

    /// <summary>Whose account it is.</summary>
    public string AppLabel { get; }

    public string IconPath { get; }

    /// <summary>The other apps that see it.</summary>
    public IReadOnlyList<AccountViewer> SeenBy { get; }

    public bool HasViewers => SeenBy.Count > 0;
}

/// <summary>
/// Settings > Accounts (ADR 0245): every account the user has in Andruna,
/// Google's and those of apps, with the app whose it is; one is removed after
/// a confirmation (the page's), and an app that sees it stops seeing it.
/// </summary>
public sealed class AccountsViewModel(IAccountClient client, IStrings strings, string locale, Func<bool> isInstalled) : ObservableObject
{
    private IReadOnlyList<AccountRow> _accounts = [];
    private UserMessage? _notice;
    private bool _isLoading;
    private bool _isLoaded;
    private bool _changing;

    public IReadOnlyList<AccountRow> Accounts
    {
        get => _accounts;
        private set => SetProperty(ref _accounts, value);
    }

    public bool IsLoading
    {
        get => _isLoading;
        private set => SetProperty(ref _isLoading, value);
    }

    /// <summary>Whether the accounts were read and there is none.</summary>
    public bool IsEmpty => _isLoaded && Accounts.Count == 0;

    /// <summary>What could not be read or changed, or null.</summary>
    public UserMessage? Notice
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

    public async Task LoadAsync()
    {
        if (IsLoading)
        {
            return;
        }

        IsLoading = true;
        try
        {
            var r = await client.ListAccountsAsync(locale);
            if (!r.IsOk)
            {
                // What was shown stays; "not known" is not "none".
                Notice = ServiceMessages.ForResult(r, isInstalled(), strings);
                return;
            }

            Accounts = r.Value!.Select(e => new AccountRow(e, strings))
                .OrderBy(a => !a.IsGoogle)
                .ThenBy(a => a.AppLabel, StringComparer.CurrentCultureIgnoreCase)
                .ThenBy(a => a.Name, StringComparer.CurrentCultureIgnoreCase)
                .ToList();
            _isLoaded = true;
            Notice = null;
        }
        finally
        {
            IsLoading = false;
            OnPropertyChanged(nameof(IsEmpty));
        }
    }

    /// <summary>What the confirmation of a removal says.</summary>
    public string RemovalText(AccountRow row) => row.IsGoogle
        ? strings.Format("AccountsRemoveGoogleMessage", Dialogs.PermissionPrompt.Isolate(row.Name))
        : strings.Format("AccountsRemoveMessage", Dialogs.PermissionPrompt.Isolate(row.Name), Dialogs.PermissionPrompt.Isolate(row.AppLabel));

    /// <summary>Removes the account; the page asked before.</summary>
    public Task RemoveAsync(AccountRow row) => ChangeAsync(() => client.RemoveAccountAsync(row.Account));

    /// <summary>The app stops seeing the account.</summary>
    public Task HideAsync(AccountViewer viewer) => ChangeAsync(() => client.HideAccountAsync(viewer.Account.Account, viewer.Package));

    private async Task ChangeAsync(Func<Task<SysdResult<bool>>> change)
    {
        if (_changing)
        {
            return;
        }

        _changing = true;
        try
        {
            var r = await change();
            await LoadAsync();
            if (!r.IsOk)
            {
                Notice = new UserMessage(
                    strings.Get("AccountsFailedTitle"),
                    r.ErrorCode is { } code ? ServiceMessages.ForError(code, strings) : ServiceMessages.ForResult(r, isInstalled(), strings).Message);
            }
        }
        finally
        {
            _changing = false;
        }
    }
}
