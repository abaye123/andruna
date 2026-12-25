using System.Collections.ObjectModel;
using Andruna.Manager.Core.Components;
using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Mvvm;
using Andruna.Manager.Core.Sysd;

namespace Andruna.Manager.Core.ViewModels;

/// <summary>Where a component stands.</summary>
public enum ComponentStatus
{
    Available,
    NeedsNewerAndruna,
    Installed,
    UpdateAvailable,

    /// <summary>Installed, but the user removed one of its apps since.</summary>
    AppsMissing,

    /// <summary>An install that did not end, and was not undone.</summary>
    Unfinished,
}

/// <summary>A licence as the page links it.</summary>
public sealed record LicenceLink(string Name, Uri Address);

/// <summary>One card of the page.</summary>
public sealed class ComponentItem : ObservableObject
{
    private bool _isWorking;
    private bool _isEnabled = true;
    private bool _isDownloading;
    private double _progress;
    private string _progressText = string.Empty;

    internal ComponentItem(string id, string name, ComponentStatus status, ComponentPackage? package)
    {
        Id = id;
        Name = name;
        Status = status;
        Package = package;
        Licences = [.. (package?.Licences ?? []).Select(l => new LicenceLink(l.Id, new Uri(l.Url)))];
        SourceAddress = package is null ? null : new Uri(package.Source);
    }

    public string Id { get; }

    public string Name { get; }

    public ComponentStatus Status { get; }

    /// <summary>The package of the list, or null for one that is only installed, or needs a newer Andruna.</summary>
    public ComponentPackage? Package { get; }

    public string Description { get; init; } = string.Empty;

    public string StatusText { get; init; } = string.Empty;

    /// <summary>Version, size, and the files in it.</summary>
    public string DetailText { get; init; } = string.Empty;

    public IReadOnlyList<LicenceLink> Licences { get; }

    public Uri? SourceAddress { get; }

    public bool HasPackage => Package is not null;

    /// <summary>The button's text, empty for no button.</summary>
    public string ActionText { get; init; } = string.Empty;

    internal bool CanRemove { get; init; }

    internal bool CanDiscard { get; init; }

    public bool ShowsAction => ActionText.Length > 0 && !IsWorking;

    public bool ShowsRemove => CanRemove && !IsWorking;

    /// <summary>A part of the download is kept, and can be deleted.</summary>
    public bool ShowsDiscard => CanDiscard && !IsWorking;

    public bool IsWorking
    {
        get => _isWorking;
        internal set
        {
            if (SetProperty(ref _isWorking, value))
            {
                OnPropertyChanged(nameof(ShowsAction));
                OnPropertyChanged(nameof(ShowsRemove));
                OnPropertyChanged(nameof(ShowsDiscard));
            }
        }
    }

    /// <summary>Its buttons can be used: nothing runs, for this component or another.</summary>
    public bool IsEnabled
    {
        get => _isEnabled;
        internal set => SetProperty(ref _isEnabled, value);
    }

    /// <summary>The download runs and can be stopped.</summary>
    public bool IsDownloading
    {
        get => _isDownloading;
        internal set => SetProperty(ref _isDownloading, value);
    }

    /// <summary>0 to 1.</summary>
    public double Progress
    {
        get => _progress;
        internal set => SetProperty(ref _progress, value);
    }

    public string ProgressText
    {
        get => _progressText;
        internal set => SetProperty(ref _progressText, value);
    }
}

/// <summary>
/// The page of extra components (ADR 0286). Nothing is contacted before
/// <see cref="LoadAsync"/>, which the page calls when it is opened.
/// </summary>
public sealed class ComponentsViewModel(ComponentService components, ServiceConnection service, IStrings strings, string language, bool isOffered) : ObservableObject
{
    private ComponentCatalogue? _catalogue;
    private UserMessage? _notice;
    private bool _isLoading;
    private bool _isWorking;
    private bool _isReady;
    private string _leftOutText = string.Empty;
    private CancellationTokenSource? _stop;

    public ObservableCollection<ComponentItem> Items { get; } = [];

    public bool IsLoading
    {
        get => _isLoading;
        private set
        {
            if (SetProperty(ref _isLoading, value))
            {
                OnPropertyChanged(nameof(EmptyText));
            }
        }
    }

    /// <summary>What went wrong, or null.</summary>
    public UserMessage? Notice
    {
        get => _notice;
        private set
        {
            if (SetProperty(ref _notice, value))
            {
                OnPropertyChanged(nameof(HasNotice));
                OnPropertyChanged(nameof(EmptyText));
            }
        }
    }

    public bool HasNotice => Notice is not null;

    /// <summary>Why the list is empty when nothing is wrong: no packages are offered (yet).</summary>
    public string EmptyText => IsLoading || HasNotice || Items.Any(i => i.HasPackage || i.Status == ComponentStatus.NeedsNewerAndruna) ? string.Empty : strings.Get("ComponentsNone");

    /// <summary>How many entries of the list break a rule and are not shown.</summary>
    public string LeftOutText
    {
        get => _leftOutText;
        private set => SetProperty(ref _leftOutText, value);
    }

    /// <summary>Reads what is installed, and gets the list when there is an address for it.</summary>
    public async Task LoadAsync()
    {
        if (IsLoading || _isWorking)
        {
            return;
        }

        Notice = null;
        var opened = components.Open();
        _isReady = opened == ComponentFailure.None;
        if (!_isReady)
        {
            Notice = Explain("ComponentsListFailed", new ComponentResult(opened));
            return;
        }

        // From here, so that nothing starts beside it: sysd may take seconds to answer.
        IsLoading = true;
        using var stop = new CancellationTokenSource();
        _stop = stop;
        try
        {
            await RefreshAsync();
            if (!isOffered)
            {
                return;
            }

            var r = await components.LoadAsync(stop.Token);
            _catalogue = r.Catalogue;
            LeftOutText = r.Catalogue is { Refused.Count: > 0 and var n } ? strings.Format("ComponentsLeftOut", n) : string.Empty;
            await RefreshAsync();
            if (r.Failure != ComponentFailure.None)
            {
                Notice = Explain("ComponentsListFailed", new ComponentResult(r.Failure));
            }
        }
        catch (OperationCanceledException)
        {
            // The page was left.
        }
        finally
        {
            _stop = null;
            IsLoading = false;
        }
    }

    /// <summary>Installs or updates; continues a download that was stopped.</summary>
    public async Task InstallAsync(ComponentItem item)
    {
        if (item.Package is not { } package || !Begin(item))
        {
            return;
        }

        using var stop = new CancellationTokenSource();
        _stop = stop;
        item.IsDownloading = true;
        var percent = -1;
        // Back on the caller's thread: the page listens. A step for each percent.
        var report = new Progress<int>(p =>
        {
            item.Progress = p / 100.0;
            item.ProgressText = strings.Format(p == 100 ? "ComponentsInstalling" : "ComponentsDownloading", p);
            item.IsDownloading = p < 100 && item.IsWorking;
        });
        void Tell(long bytes)
        {
            var p = (int)(bytes * 100 / package.Size);
            if (Interlocked.Exchange(ref percent, p) != p)
            {
                ((IProgress<int>)report).Report(p);
            }
        }

        try
        {
            var r = await components.InstallAsync(package, Tell, stop.Token);
            _stop = null;
            await EndAsync(item);
            if (r.Failure != ComponentFailure.None)
            {
                Notice = Explain("ComponentsInstallFailed", r, item.Name);
            }
        }
        catch (OperationCanceledException)
        {
            // The user stopped the download, or left the page; what arrived is kept.
            _stop = null;
            await EndAsync(item);
        }
        finally
        {
            // Also after an error nobody expected, the page must not stay locked.
            _stop = null;
            Release(item);
        }
    }

    /// <summary>
    /// Removes a component after <paramref name="confirm"/> said yes to the
    /// text that names the apps that go. Nothing else can start while it asks:
    /// an install's dialog would open over the question.
    /// </summary>
    public async Task RemoveAsync(ComponentItem item, Func<string, Task<bool>> confirm)
    {
        if (!Begin(item))
        {
            return;
        }

        try
        {
            if (!await confirm(RemovalText(item)))
            {
                return;
            }

            var r = await components.RemoveAsync(item.Id);
            await EndAsync(item);
            if (r.Failure != ComponentFailure.None)
            {
                Notice = Explain("ComponentsRemoveFailed", r, item.Name);
            }
        }
        finally
        {
            Release(item);
        }
    }

    private string RemovalText(ComponentItem item) => components.AppsToRemove(item.Id) is { Count: > 0 } apps
        ? strings.Format("ComponentsRemoveMessage", string.Join(", ", apps.Select(a => Ltr(a.Package))))
        : strings.Get("ComponentsRemoveNoApps");

    /// <summary>Deletes the kept part of a download.</summary>
    public async Task DiscardAsync(ComponentItem item)
    {
        if (Begin(item))
        {
            components.Discard();
            await EndAsync(item);
        }
    }

    /// <summary>Stops the download, or the list's; what arrived stays and is continued next time.</summary>
    public void Stop() => _stop?.Cancel();

    private bool Begin(ComponentItem item)
    {
        if (_isWorking || IsLoading || !_isReady)
        {
            return false;
        }

        _isWorking = true;
        Notice = null;
        item.ProgressText = string.Empty;
        item.IsWorking = true;
        foreach (var i in Items)
        {
            i.IsEnabled = false;
        }

        return true;
    }

    private async Task EndAsync(ComponentItem item)
    {
        await RefreshAsync();
        Release(item);
    }

    private void Release(ComponentItem item)
    {
        item.IsWorking = false;
        item.IsDownloading = false;
        foreach (var i in Items)
        {
            i.IsEnabled = true;
        }

        _isWorking = false;
    }

    private async Task RefreshAsync()
    {
        // Starts sysd when it does not run yet.
        var snapshot = await service.CheckAsync();
        var there = snapshot.State == ServiceState.Running ? (await components.InstalledAsync()).Value : null;
        var state = components.State;
        var items = new List<ComponentItem>();
        foreach (var p in _catalogue?.Packages ?? [])
        {
            items.Add(Item(p.Id, p.Name, p, there));
        }

        foreach (var n in _catalogue?.Newer ?? [])
        {
            // It may be installed in an earlier version, which can be removed.
            items.Add(new ComponentItem(n.Id, n.Name.In(language), ComponentStatus.NeedsNewerAndruna, null)
            {
                StatusText = strings.Format("ComponentsNeedsNewer", Ltr(n.MinAndruna)),
                CanRemove = there is not null && components.AppsToRemove(n.Id) is not null,
            });
        }

        // Installed, and not in the list (any more, or because it did not come).
        foreach (var c in state.Installed.Append(state.Unfinished).OfType<InstalledComponent>().DistinctBy(c => c.Id).Where(c => items.All(i => i.Id != c.Id)).ToList())
        {
            items.Add(Item(c.Id, c.Name, null, there));
        }

        Items.Clear();
        foreach (var i in items)
        {
            Items.Add(i);
        }

        if (there is null)
        {
            Notice = ServiceMessages.For(snapshot, strings) ?? new UserMessage(strings.Get("ServiceErrorTitle"), strings.Get("ComponentsFailService"));
        }

        OnPropertyChanged(nameof(EmptyText));
    }

    private ComponentItem Item(string id, LocalText name, ComponentPackage? p, HashSet<string>? there)
    {
        var installed = components.State.Installed.FirstOrDefault(c => c.Id == id);
        var status = components.State.Unfinished?.Id == id ? ComponentStatus.Unfinished
            : installed is null ? ComponentStatus.Available
            : there is not null && installed.Apps.Any(a => !there.Contains(a.Package)) ? ComponentStatus.AppsMissing
            : p is not null && Updates.SemVersion.Parse(p.Version)!.CompareTo(Updates.SemVersion.Parse(installed.Version)) > 0 ? ComponentStatus.UpdateAvailable
            : ComponentStatus.Installed;
        var downloaded = p is null ? 0 : components.Downloaded(p);
        return new ComponentItem(id, name.In(language), status, p)
        {
            Description = p?.Description.In(language) ?? string.Empty,
            StatusText = status switch
            {
                ComponentStatus.Installed => strings.Format("ComponentsInstalled", Ltr(installed!.Version)),
                ComponentStatus.UpdateAvailable => strings.Format("ComponentsUpdateAvailable", Ltr(installed!.Version), Ltr(p!.Version)),
                ComponentStatus.AppsMissing => strings.Get("ComponentsAppsMissing"),
                ComponentStatus.Unfinished => strings.Get("ComponentsUnfinished"),
                _ => string.Empty,
            },
            DetailText = p is null ? string.Empty : strings.Format(
                "ComponentsDetails", Ltr(p.Version), PackageList.FormatSize((ulong)p.Size), string.Join(", ", p.Contents.Select(c => Ltr(c.Name)))),
            // Without sysd's answer nothing can be installed or removed.
            ActionText = p is null || there is null || status == ComponentStatus.Installed ? string.Empty
                : strings.Get(downloaded > 0 ? "ComponentsContinue" : status == ComponentStatus.UpdateAvailable ? "ComponentsUpdate" : "ComponentsInstall"),
            CanRemove = there is not null && components.AppsToRemove(id) is not null,
            CanDiscard = downloaded > 0,
        };
    }

    private UserMessage Explain(string title, ComponentResult r, string? name = null)
    {
        var text = r.Failure switch
        {
            ComponentFailure.Service when r.ServiceError is { } code => ServiceMessages.ForError(code, strings),
            ComponentFailure.HalfInstalled => strings.Format("ComponentsFailHalfInstalled", Names(r)),
            ComponentFailure.HalfRemoved => strings.Format("ComponentsFailHalfRemoved", Names(r)),
            _ => strings.Get(r.Failure switch
            {
                ComponentFailure.Blocked => "ComponentsFailBlocked",
                ComponentFailure.Server => "ComponentsFailServer",
                ComponentFailure.Untrusted => "ComponentsFailUntrusted",
                ComponentFailure.OlderList => "ComponentsFailOlderList",
                ComponentFailure.UnknownList => "ComponentsFailUnknownList",
                ComponentFailure.Changed => "ComponentsFailChanged",
                ComponentFailure.Corrupt => "ComponentsFailCorrupt",
                ComponentFailure.BadPackage => "ComponentsFailBadPackage",
                ComponentFailure.NoSpace => "ComponentsFailNoSpace",
                ComponentFailure.Disk => "ComponentsFailDisk",
                ComponentFailure.InUse => "ComponentsFailInUse",
                ComponentFailure.StateUnreadable => "ComponentsFailState",
                ComponentFailure.Service => "ComponentsFailService",
                ComponentFailure.NotInstalled => "ComponentsFailNotInstalled",
                ComponentFailure.OtherUnfinished => "ComponentsFailOtherUnfinished",
                _ => "ComponentsFailNetwork",
            }),
        };
        return new UserMessage(name is null ? strings.Get(title) : strings.Format(title, name), text);
    }

    private static string Names(ComponentResult r) => string.Join(", ", (r.Left ?? []).Select(Ltr));

    private static string Ltr(string text) => "\u2066" + text + "\u2069";
}
