using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Mvvm;
using Andruna.Manager.Core.Sysd;

namespace Andruna.Manager.Core.ViewModels;

/// <summary>A row of the passwords page: one saved sign-in.</summary>
public sealed class PasswordRow(SavedSignIn signIn, bool canReveal, IStrings strings)
{
    public ulong Id => signIn.Owner.Id;

    public string Package => signIn.Owner.Package;

    public string Label => signIn.Owner.Label;

    public string IconPath => signIn.Owner.IconPngPath;

    public bool HasIcon => IconPath.Length > 0;

    public string User => signIn.User;

    public string UserText => User.Length > 0 ? User : strings.Get("PasswordsNoUser");

    /// <summary>That the app is not installed, or is another one now; else empty.</summary>
    public string State => signIn.Owner.App switch
    {
        PasswordApp.NotInstalled => strings.Get("PasswordsNotInstalled"),
        PasswordApp.OtherSigner => strings.Get("PasswordsOtherSigner"),
        _ => string.Empty,
    };

    public bool HasState => State.Length > 0;

    /// <summary>Showing and copying need Windows Hello.</summary>
    public bool CanReveal => canReveal;

    // For screen readers: every row has the same buttons.
    public string ShowName => Name("PasswordsShowName");

    public string CopyName => Name("PasswordsCopyName");

    public string EditName => Name("PasswordsEditName");

    public string DeleteName => Name("PasswordsDeleteName");

    public bool Matches(string text) =>
        Label.Contains(text, StringComparison.CurrentCultureIgnoreCase)
        || User.Contains(text, StringComparison.CurrentCultureIgnoreCase)
        || Package.Contains(text, StringComparison.OrdinalIgnoreCase);

    private string Name(string key) => key switch
    {
        "PasswordsShowName" => strings.Format("PasswordsShowName", Label, UserText),
        "PasswordsCopyName" => strings.Format("PasswordsCopyName", Label, UserText),
        "PasswordsEditName" => strings.Format("PasswordsEditName", Label, UserText),
        _ => strings.Format("PasswordsDeleteName", Label, UserText),
    };
}

/// <summary>An app whose passwords are never asked about.</summary>
public sealed class NeverRow(PasswordOwner owner, IStrings strings)
{
    public ulong Id => owner.Id;

    public string Label => owner.Label;

    public string Package => owner.Package;

    public string AllowName => strings.Format("PasswordsAllowName", Label);
}

/// <summary>
/// The passwords page (ADR 0208): the saved sign-ins, the switch for the
/// whole feature and the apps that are never asked about. sysd keeps them;
/// this page gets a password only to show it, after Windows Hello, and
/// keeps none. Showing and copying wait for the user, so they go over a
/// connection of their own (<paramref name="verifying"/>).
/// </summary>
public sealed class PasswordsViewModel(IPasswordClient client, IPasswordClient verifying, IStrings strings, string locale, ServiceConnection? service = null)
    : ObservableObject
{
    private PasswordList? _list;
    private IReadOnlyList<PasswordRow> _rows = [];
    private IReadOnlyList<NeverRow> _never = [];
    private string _search = string.Empty;
    private UserMessage? _problem;
    private string _notice = string.Empty;
    private bool _busy;

    public bool IsLoaded => _list is not null;

    public bool IsEnabled => _list?.Enabled == true;

    /// <summary>One change at a time.</summary>
    public bool CanChange => IsLoaded && !_busy;

    public IReadOnlyList<PasswordRow> Rows
    {
        get => _rows;
        private set => SetProperty(ref _rows, value);
    }

    public IReadOnlyList<NeverRow> Never
    {
        get => _never;
        private set => SetProperty(ref _never, value);
    }

    public bool HasNever => Never.Count > 0;

    public bool HasEntries => _list?.Entries.Count > 0;

    /// <summary>What stands in place of the rows, or empty.</summary>
    public string EmptyText => _list is null || Rows.Count > 0 ? string.Empty
        : HasEntries ? strings.Get("PasswordsNothingFound")
        : strings.Get("PasswordsEmpty");

    /// <summary>Without Windows Hello passwords cannot be shown or copied here.</summary>
    public bool NeedsHello => _list is { HelloAvailable: false } && HasEntries;

    public string SearchText
    {
        get => _search;
        set
        {
            if (SetProperty(ref _search, value))
            {
                Filter();
            }
        }
    }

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

    /// <summary>What the last action did (copied, deleted), or empty.</summary>
    public string Notice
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

    public bool HasNotice => Notice.Length > 0;

    public async Task LoadAsync()
    {
        if (service is not null)
        {
            var snapshot = await service.CheckAsync();
            if (ServiceMessages.For(snapshot, strings) is { } down)
            {
                Problem = down;
                return;
            }
        }

        await ReadAsync();
    }

    private async Task ReadAsync()
    {
        var r = await client.ListPasswordsAsync(locale);
        if (!r.IsOk)
        {
            Fail(r);
            return;
        }

        Problem = null;
        _list = r.Value;
        Never = _list!.Never.Select(n => new NeverRow(n, strings)).ToList();
        Filter();
        OnPropertyChanged(nameof(IsLoaded));
        OnPropertyChanged(nameof(IsEnabled));
        OnPropertyChanged(nameof(CanChange));
        OnPropertyChanged(nameof(HasNever));
        OnPropertyChanged(nameof(HasEntries));
        OnPropertyChanged(nameof(NeedsHello));
    }

    private void Filter()
    {
        var text = _search.Trim();
        Rows = (_list?.Entries ?? [])
            .Select(e => new PasswordRow(e, _list!.HelloAvailable, strings))
            .Where(r => text.Length == 0 || r.Matches(text))
            .OrderBy(r => r.Label, StringComparer.CurrentCultureIgnoreCase)
            .ThenBy(r => r.User, StringComparer.CurrentCultureIgnoreCase)
            .ToList();
        OnPropertyChanged(nameof(EmptyText));
    }

    private void Fail<T>(SysdResult<T> r) => Problem = r.ErrorCode is { } code
        ? new UserMessage(strings.Get("PasswordsFailedTitle"), ServiceMessages.ForError(code, strings))
        : ServiceMessages.ForResult(r, service?.Host.IsInstalled ?? true, strings);

    /// <summary>Runs one change and reads the list again.</summary>
    private async Task<bool> ChangeAsync(Func<Task<SysdResult<bool>>> call, string done)
    {
        if (!CanChange)
        {
            return false;
        }

        SetBusy(true);
        try
        {
            Notice = string.Empty;
            var r = await call();
            await ReadAsync();
            if (!r.IsOk)
            {
                Fail(r);
                return false;
            }

            Notice = done;
            return true;
        }
        finally
        {
            SetBusy(false);
        }
    }

    private void SetBusy(bool value)
    {
        _busy = value;
        OnPropertyChanged(nameof(CanChange));
    }

    public Task SetEnabledAsync(bool enabled) => IsLoaded && enabled != IsEnabled
        ? ChangeAsync(() => client.SetPasswordsEnabledAsync(enabled), string.Empty)
        : Task.CompletedTask;

    public Task DeleteAsync(PasswordRow row) =>
        ChangeAsync(() => client.DeletePasswordsAsync([row.Id]), strings.Get("PasswordsDeleted"));

    public Task AllowSavingAsync(NeverRow row) =>
        ChangeAsync(() => client.AllowSavingAsync(row.Id), string.Empty);

    /// <summary>
    /// Saves the user name and, unless <paramref name="password"/> is empty,
    /// the password. Null when it was saved, else why not (shown in the
    /// dialog, which stays open).
    /// </summary>
    public async Task<string?> EditAsync(PasswordRow row, string user, string password)
    {
        var r = await client.EditPasswordAsync(row.Id, user.Trim(), password.Length > 0 ? password : null);
        if (r.ErrorCode == SysdErrorCode.InvalidChoice)
        {
            return strings.Get("PasswordsEditTaken");
        }

        if (!r.IsOk)
        {
            return r.ErrorCode is { } code ? ServiceMessages.ForError(code, strings)
                : ServiceMessages.ForResult(r, service?.Host.IsInstalled ?? true, strings).Message;
        }

        await ReadAsync();
        Notice = strings.Get("PasswordsEdited");
        return null;
    }

    /// <summary>The password to show, after Windows Hello over <paramref name="window"/>; null when it is not shown.</summary>
    public Task<string?> RevealAsync(PasswordRow row, nint window) =>
        VerifiedAsync(() => verifying.RevealPasswordAsync(row.Id, window), string.Empty);

    /// <summary>Copies the password, after Windows Hello; sysd clears it after a minute.</summary>
    public async Task CopyAsync(PasswordRow row, nint window) =>
        await VerifiedAsync(() => verifying.CopyPasswordAsync(row.Id, window), strings.Get("PasswordsCopied"));

    private async Task<string?> VerifiedAsync(Func<Task<SysdResult<PasswordAnswer>>> call, string done)
    {
        if (!CanChange)
        {
            return null;
        }

        SetBusy(true);
        try
        {
            Notice = string.Empty;
            Problem = null;
            var r = await call();
            if (!r.IsOk)
            {
                Fail(r);
                return null;
            }

            if (r.Value!.Verified)
            {
                Notice = done;
                return r.Value.Password;
            }

            if (r.Value.Outcome != PasswordAnswer.Canceled)
            {
                Problem = new UserMessage(strings.Get("PasswordsNotVerifiedTitle"), strings.Get("PasswordsNotVerifiedMessage"));
            }

            return null;
        }
        finally
        {
            SetBusy(false);
        }
    }
}
