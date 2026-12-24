using System.Collections.ObjectModel;
using System.Windows.Input;
using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Mvvm;
using Andruna.Manager.Core.Platform;
using Andruna.Manager.Core.Settings;
using Andruna.Manager.Core.Sysd;

namespace Andruna.Manager.Core.ViewModels;

/// <summary>
/// One installed app as a tile (grid view) or a row (list view) in the
/// library. <see cref="IconPath"/> is the PNG sysd rendered from the APK, or
/// empty when there is none.
/// </summary>
public sealed class PackageTile(string packageName, string label, string versionText, string iconPath = "", string sizeText = "")
{
    public string PackageName { get; } = packageName;

    public string Label { get; } = label;

    public string VersionText { get; } = versionText;

    public string IconPath { get; } = iconPath;

    public string SizeText { get; } = sizeText;

    public bool HasIcon => IconPath.Length > 0 && File.Exists(IconPath);

    /// <summary>"Running in the background", or empty (ADR 0187).</summary>
    public string StateText { get; init; } = string.Empty;

    /// <summary>The tile's last line: that the app runs in the background, else its size.</summary>
    public string SizeOrStateText => StateText.Length > 0 ? StateText : SizeText;

    /// <summary>The row's second line: version, size and state, as far as sysd reported them.</summary>
    public string DetailText => string.Join("  ·  ", new[] { VersionText, SizeText.Length > 0 ? "⁦" + SizeText + "⁩" : string.Empty, StateText }.Where(s => s.Length > 0));

    /// <summary>False when the app cannot be opened (no launcher activity); the Open button is then disabled.</summary>
    public bool CanOpen { get; init; } = true;

    /// <summary>The Open button's name for screen readers and its tooltip ("Open Notes").</summary>
    public string OpenName { get; init; } = string.Empty;

    /// <summary>The name of the button that opens the tile's menu, for screen readers, and its tooltip.</summary>
    public string MoreName { get; init; } = string.Empty;

    /// <summary>Opens the app as the app page's Open button does (<see cref="AppOpening"/>).</summary>
    public ICommand OpenCommand { get; init; } = new RelayCommand(() => { }, canExecute: false);

    /// <summary>The tile's name for screen readers (a list item is named by its item's text).</summary>
    public override string ToString() => Label;
}

/// <summary>
/// The library: the installed apps as reported by sysd, as tiles or as a
/// list (the choice is kept in the manager's settings), each with Open.
/// Nothing is shown that sysd did not report; when sysd is unavailable the
/// page says so.
/// </summary>
public sealed class LibraryViewModel : ObservableObject
{
    /// <summary>File types the install picker offers (P-3).</summary>
    public static readonly IReadOnlyList<string> PackageFileTypes = LaunchRequest.InstallableFileTypes;

    private readonly ServiceConnection _service;
    private readonly IStrings _strings;
    private readonly IAppLauncher _launcher;
    private readonly SettingsStore _settings;
    private readonly string _locale;
    private readonly List<PackageTile> _all = [];
    private bool _isLoading;
    private UserMessage? _problem;
    private UserMessage? _notice;
    private bool _loaded;
    private bool _namesOnly;
    private string _searchText = string.Empty;
    private LibraryView _view;

    public LibraryViewModel(ServiceConnection service, IStrings strings, IAppLauncher launcher, SettingsStore settings, string locale = "en-US")
    {
        _service = service;
        _strings = strings;
        _launcher = launcher;
        _settings = settings;
        _locale = locale;
        _view = settings.Load().LibraryView;
        RefreshCommand = new AsyncCommand(RefreshAsync);
    }

    /// <summary>The tiles that match <see cref="SearchText"/>.</summary>
    public ObservableCollection<PackageTile> Packages { get; } = [];

    public AsyncCommand RefreshCommand { get; }

    /// <summary>Grid or list; a change is saved in the settings file, so the next start shows the same.</summary>
    public LibraryView View
    {
        get => _view;
        set
        {
            if (!SetProperty(ref _view, value))
            {
                return;
            }

            OnPropertyChanged(nameof(IsGridView));
            OnPropertyChanged(nameof(IsListView));
            try
            {
                _settings.Update(s => s with { LibraryView = value });
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                // The view still changes; only the next start will not remember it.
            }
        }
    }

    public bool IsGridView => View == LibraryView.Grid;

    public bool IsListView => View == LibraryView.List;

    /// <summary>Why the last Open failed, or null.</summary>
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

    /// <summary>The user closed the notice.</summary>
    public void DismissNotice() => Notice = null;

    /// <summary>Opens the app of <paramref name="tile"/>, with the app page's code path and messages.</summary>
    public void Open(PackageTile tile) => Notice = AppOpening.Open(_launcher, _strings, tile.PackageName, tile.Label);

    public bool IsLoading
    {
        get => _isLoading;
        private set
        {
            if (SetProperty(ref _isLoading, value))
            {
                OnPropertyChanged(nameof(ShowEmptyState));
            }
        }
    }

    /// <summary>Why the list cannot be shown, or null when sysd answered.</summary>
    public UserMessage? Problem
    {
        get => _problem;
        private set
        {
            if (SetProperty(ref _problem, value))
            {
                OnPropertyChanged(nameof(HasProblem));
                OnPropertyChanged(nameof(EmptyTitle));
                OnPropertyChanged(nameof(EmptyMessage));
            }
        }
    }

    public bool HasProblem => Problem is not null;

    /// <summary>True when sysd reported only package names (it does not know ListPackageInfo yet).</summary>
    public bool NamesOnly
    {
        get => _namesOnly;
        private set => SetProperty(ref _namesOnly, value);
    }

    /// <summary>Filters the tiles by label or package name, ignoring case.</summary>
    public string SearchText
    {
        get => _searchText;
        set
        {
            if (SetProperty(ref _searchText, value ?? string.Empty))
            {
                ApplyFilter();
            }
        }
    }

    /// <summary>The number of installed apps, before filtering.</summary>
    public int TotalCount => _all.Count;

    public bool ShowEmptyState => _loaded && !IsLoading && _all.Count == 0;

    /// <summary>True when apps are installed but none matches the search.</summary>
    public bool ShowNoMatches => _all.Count > 0 && Packages.Count == 0;

    public string EmptyTitle => HasProblem ? _strings.Get("LibraryNoServiceTitle") : _strings.Get("LibraryEmptyTitle");

    public string EmptyMessage => HasProblem ? _strings.Get("LibraryNoServiceMessage") : _strings.Get("LibraryEmptyMessage");

    public async Task RefreshAsync()
    {
        IsLoading = true;
        try
        {
            var snapshot = await _service.CheckAsync();
            _all.Clear();
            if (snapshot.State != ServiceState.Running)
            {
                Problem = ServiceMessages.For(snapshot, _strings);
                return;
            }

            var (list, hasDetails) = await PackageList.LoadAsync(_service.Client, _locale);
            if (!list.IsOk)
            {
                Problem = ServiceMessages.ForResult(list, _service.Host.IsInstalled, _strings);
                return;
            }

            // An older sysd does not tell what runs.
            var running = await _service.Client.ListRunningAppsAsync();
            var background = running.IsOk
                ? running.Value!.Where(a => a.State == RunState.Background).Select(a => a.Package).ToHashSet()
                : [];
            Problem = null;
            NamesOnly = !hasDetails;
            foreach (var p in list.Value!)
            {
                _all.Add(Tile(p, background.Contains(p.Name)));
            }

            _all.Sort((a, b) => StringComparer.CurrentCultureIgnoreCase.Compare(a.Label, b.Label));
        }
        finally
        {
            ApplyFilter();
            _loaded = true;
            IsLoading = false;
            OnPropertyChanged(nameof(ShowEmptyState));
            OnPropertyChanged(nameof(TotalCount));
        }
    }

    private PackageTile Tile(PackageSummary p, bool background)
    {
        var label = p.Info is { } i && !string.IsNullOrWhiteSpace(i.Label) ? i.Label : p.Name;
        var canOpen = AppOpening.CanOpen(p.Info);
        PackageTile? tile = null;

        // The command needs the tile it belongs to.
        tile = new PackageTile(
            p.Name,
            label,
            p.Info is { } v ? PackageList.FormatVersion(v) : string.Empty,
            p.Info?.IconPngPath ?? string.Empty,
            p.Info is { } s ? PackageList.FormatSize(s.SizeBytes) : string.Empty)
        {
            CanOpen = canOpen,
            StateText = background ? _strings.Get("LibraryRunsInBackground") : string.Empty,
            OpenName = _strings.Format("LibraryOpenApp", label),
            MoreName = _strings.Format("LibraryMoreActions", label),
            OpenCommand = new RelayCommand(() => Open(tile!), canOpen),
        };
        return tile;
    }

    private void ApplyFilter()
    {
        Packages.Clear();
        var q = SearchText.Trim();
        foreach (var t in _all.Where(t => q.Length == 0 ||
                     t.Label.Contains(q, StringComparison.CurrentCultureIgnoreCase) ||
                     t.PackageName.Contains(q, StringComparison.OrdinalIgnoreCase)))
        {
            Packages.Add(t);
        }

        OnPropertyChanged(nameof(ShowNoMatches));
    }
}
