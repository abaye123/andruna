using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Mvvm;
using Andruna.Manager.Core.Platform;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.Updates;

namespace Andruna.Manager.Core.ViewModels;

/// <summary>
/// Where to get apps (ADR 0244): Aurora Store with a button that gets and
/// installs it, and links to other places. <paramref name="install"/> shows
/// the install dialog for a file that must be the given app, and ends with it.
/// </summary>
public sealed class GetAppsViewModel(
    AuroraStore aurora,
    ServiceConnection service,
    IStrings strings,
    IAppLauncher launcher,
    Func<string, ExpectedApp, Task> install) : ObservableObject
{
    private bool _isInstalled;
    private bool _isDownloading;
    private double _progress;
    private UserMessage? _notice;
    private CancellationTokenSource? _download;

    /// <summary>Aurora Store is installed: the button opens it.</summary>
    public bool IsInstalled
    {
        get => _isInstalled;
        private set
        {
            if (SetProperty(ref _isInstalled, value))
            {
                OnPropertyChanged(nameof(ActionText));
            }
        }
    }

    public string ActionText => strings.Get(IsInstalled ? "InstallOpenApp" : "GetAppsAuroraInstall");

    public bool IsDownloading
    {
        get => _isDownloading;
        private set
        {
            if (SetProperty(ref _isDownloading, value))
            {
                OnPropertyChanged(nameof(IsIdle));
            }
        }
    }

    public bool IsIdle => !IsDownloading;

    /// <summary>The download's progress, 0 to 1.</summary>
    public double Progress
    {
        get => _progress;
        private set => SetProperty(ref _progress, value);
    }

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
        var packages = await service.Client.ListPackagesAsync();
        IsInstalled = packages.IsOk && packages.Value!.Any(p => p.Name == AuroraStore.App.Package);
    }

    /// <summary>Opens Aurora Store, or downloads it and shows the install dialog.</summary>
    public async Task AuroraAsync()
    {
        if (IsDownloading)
        {
            return;
        }

        Notice = null;
        if (IsInstalled)
        {
            Notice = AppOpening.Open(launcher, strings, AuroraStore.App.Package, "Aurora Store");
            return;
        }

        using var cancel = new CancellationTokenSource();
        _download = cancel;
        Progress = 0;
        IsDownloading = true;
        string? directory = null;
        try
        {
            AuroraResult r;
            try
            {
                directory = Directory.CreateTempSubdirectory("andruna-aurora-").FullName;
                // Back on the caller's thread: the page listens.
                var report = new Progress<double>(p => Progress = p);
                r = await aurora.DownloadAsync(directory, ((IProgress<double>)report).Report, cancel.Token);
            }
            catch (OperationCanceledException)
            {
                return;
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                r = new AuroraResult(UpdateFailure.Disk, Detail: e.Message);
            }
            finally
            {
                _download = null;
                IsDownloading = false;
            }

            if (r.Path is null)
            {
                Notice = new UserMessage(strings.Get("GetAppsAuroraFailed"), Explain(r.Failure));
                return;
            }

            await install(r.Path, AuroraStore.App);
            await LoadAsync();
        }
        finally
        {
            Delete(directory);
        }
    }

    public void Cancel() => _download?.Cancel();

    private string Explain(UpdateFailure f) => strings.Get(f switch
    {
        UpdateFailure.Blocked => "GetAppsFailBlocked",
        UpdateFailure.RateLimited or UpdateFailure.Server or UpdateFailure.AssetChanged => "GetAppsFailServer",
        UpdateFailure.NoSpace => "UpdateFailNoSpace",
        UpdateFailure.Disk => "GetAppsFailDisk",
        _ => "GetAppsFailNetwork",
    });

    /// <summary>The directory was made above for this download alone.</summary>
    private static void Delete(string? directory)
    {
        try
        {
            if (directory is not null)
            {
                Directory.Delete(directory, recursive: true);
            }
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            // Windows cleans its temporary files.
        }
    }
}
