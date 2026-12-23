using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Mvvm;
using Andruna.Manager.Core.Sysd;

namespace Andruna.Manager.Core.ViewModels;

/// <summary>One app's switch below a special access.</summary>
public sealed class SpecialAccessApp(string access, string package, string label, string iconPath, bool isOn) : ObservableObject
{
    /// <summary>The access towards sysd, by its permission.</summary>
    public string Access { get; } = access;

    public string Package { get; } = package;

    public string Label { get; } = label;

    public string IconPath { get; } = iconPath;

    public bool IsOn { get; private set; } = isOn;

    /// <summary>Shows what sysd says, also when that is what was shown: a switch the user moved goes back.</summary>
    internal void Show(bool isOn)
    {
        IsOn = isOn;
        OnPropertyChanged(nameof(IsOn));
    }
}

/// <summary>A special access with the apps that ask for it.</summary>
public sealed record SpecialAccessGroup(string Access, string Title, IReadOnlyList<SpecialAccessApp> Apps);

/// <summary>
/// Settings > Special access: the accesses beyond Android's permission
/// questions (windows over others, all files, installing apps, ...), each with
/// every app that asks for it and a switch. The same settings are on each
/// app's page (ADR 0203); sysd keeps and applies them.
/// </summary>
public sealed class SpecialAccessViewModel(ServiceConnection service, IStrings strings, string locale) : ObservableObject
{
    private IReadOnlyList<SpecialAccessGroup> _groups = [];
    private UserMessage? _notice;
    private bool _isLoading;
    private bool _isLoaded;
    private bool _changing;

    public IReadOnlyList<SpecialAccessGroup> Groups
    {
        get => _groups;
        private set => SetProperty(ref _groups, value);
    }

    public bool IsLoading
    {
        get => _isLoading;
        private set => SetProperty(ref _isLoading, value);
    }

    /// <summary>Whether every app was read and none asks for a special access.</summary>
    public bool IsEmpty => _isLoaded && Groups.Count == 0 && Notice is null;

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
        Notice = null;
        try
        {
            var packages = (await PackageList.LoadAsync(service.Client, locale)).Result;
            if (!packages.IsOk)
            {
                Notice = ServiceMessages.ForResult(packages, service.Host.IsInstalled, strings);
                return;
            }

            var found = new List<SpecialAccessApp>();
            var unread = new List<string>();
            foreach (var p in packages.Value!)
            {
                var label = p.Info is { Label.Length: > 0 } i ? i.Label : p.Name;
                var settings = await service.Client.GetPermissionsAsync(p.Name);
                if (!settings.IsOk)
                {
                    // An app removed since the list was read has nothing to show.
                    if (settings.ErrorCode != SysdErrorCode.NotInstalled)
                    {
                        unread.Add(label);
                    }

                    continue;
                }

                found.AddRange(settings.Value!
                    .Where(s => Permissions.IsSpecialAccess(s.Name))
                    .Select(s => new SpecialAccessApp(s.Name, p.Name, label, p.Info?.IconPngPath ?? string.Empty, s.State != PermissionState.Off)));
            }

            Groups = found
                .GroupBy(a => a.Access)
                .Select(g => new SpecialAccessGroup(
                    g.Key,
                    Permissions.SpecialAccessTitle(g.Key, strings),
                    g.OrderBy(a => a.Label, StringComparer.CurrentCultureIgnoreCase).ToList()))
                .OrderBy(g => g.Title, StringComparer.CurrentCultureIgnoreCase)
                .ToList();
            if (unread.Count > 0)
            {
                Notice = new UserMessage(
                    strings.Get("SpecialAccessUnreadTitle"),
                    string.Join(", ", unread.Select(Dialogs.PermissionPrompt.Isolate)));
            }
        }
        finally
        {
            IsLoading = false;
            _isLoaded = true;
            OnPropertyChanged(nameof(IsEmpty));
        }
    }

    /// <summary>Turns the access on or off for the app; the switch shows what sysd answers.</summary>
    public async Task SetAsync(SpecialAccessApp app, bool allowed)
    {
        if (app.IsOn == allowed)
        {
            return;
        }

        if (_changing)
        {
            app.Show(app.IsOn);
            return;
        }

        _changing = true;
        try
        {
            var r = await service.Client.SetPermissionAsync(app.Package, app.Access, allowed);
            if (r.IsOk)
            {
                Notice = null;
                app.Show(r.Value!.Any(s => s.Name == app.Access && s.State != PermissionState.Off));
            }
            else
            {
                app.Show(app.IsOn);
                Notice = new UserMessage(
                    strings.Get("AppInstallerFailedTitle"),
                    r.ErrorCode is { } code ? ServiceMessages.ForError(code, strings) : ServiceMessages.ForResult(r, service.Host.IsInstalled, strings).Message);
            }
        }
        finally
        {
            _changing = false;
        }
    }

}
