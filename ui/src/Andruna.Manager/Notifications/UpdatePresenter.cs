using System.Diagnostics;
using System.Globalization;
using System.Runtime.InteropServices;
using Andruna.Manager.Core.Updates;
using Andruna.Manager.Core.ViewModels;
using Andruna.Manager.Localization;
using Andruna.Manager.Pages;
using Microsoft.UI.Dispatching;
using Windows.Networking.Connectivity;

namespace Andruna.Manager.Notifications;

/// <summary>
/// Automatic updates (ADR 0193) in the manager process: runs the
/// <see cref="UpdateService"/> for as long as the process runs, with or
/// without a window, tells it about the program around it, and opens its
/// two questions as windows of their own.
/// </summary>
internal sealed class UpdatePresenter : IUpdateHost, IDisposable
{
    /// <summary>Written by the installer (installer/andruna.nsi), so it says that this copy was installed.</summary>
    private const string Uninstaller = "Uninstall Andruna.exe";

    private readonly DispatcherQueue _dispatcher;
    private readonly HttpClient _http = UpdateHttp.NewHttpClient();
    private UpdateWindow? _window;

    private UpdatePresenter(DispatcherQueue dispatcher, UpdateSource source)
    {
        _dispatcher = dispatcher;
        Service = new UpdateService(
            new UpdateOptions(
                source,
                new UpdateFolder(Path.Combine(App.Paths.Root, "updates")),
                App.Identity.Version,
                App.Identity.Architecture.ToLowerInvariant(),
                AppContext.BaseDirectory,
                CultureInfo.GetCultureInfo(App.Language).LCID),
            new UpdateHttp(_http),
            this,
            new InstalledWork(AppContext.BaseDirectory));
        Vm = new UpdateViewModel(() => Service.Status, Loc.Strings, a => dispatcher.TryEnqueue(() => a()), () => AutoInstall);
        Follow(App.SettingsStore.Load());
        Service.Changed += (_, _) =>
        {
            Vm.Refresh();

            // The process may have stayed only for the updater.
            dispatcher.TryEnqueue(() => App.Instance?.ExitIfIdle());
        };
        NetworkInformation.NetworkStatusChanged += OnNetworkChanged;
    }

    /// <summary>The updater, or null for a copy that was not installed (a development build), which does not update itself.</summary>
    public static UpdatePresenter? Start(DispatcherQueue dispatcher)
    {
        if (DebugOverrides.UpdateSource is not { } source
            || (ReferenceEquals(source, UpdateSource.Product) && !File.Exists(Path.Combine(AppContext.BaseDirectory, Uninstaller))))
        {
            return null;
        }

        var presenter = new UpdatePresenter(dispatcher, source);
        _ = Task.Run(async () =>
        {
            try
            {
                await presenter.Service.RunAsync(CancellationToken.None).ConfigureAwait(false);
            }
            catch (Exception e)
            {
                // Without the updater everything else goes on; the next start tries again.
                Trace.WriteLine($"Andruna: the updater stopped: {e}");
            }
        });
        return presenter;
    }

    public UpdateService Service { get; }

    public UpdateViewModel Vm { get; }

    /// <summary>One of the updater's questions is open.</summary>
    public bool IsAsking => _window is not null;

    /// <summary>The settings changed.</summary>
    public void Follow(Core.Settings.ManagerSettings settings)
    {
        AutoCheck = settings.AutoCheckUpdates;
        AutoInstall = settings.AutoInstallUpdates;
        Service.Wake();
        Vm.Refresh();
    }

    public bool AutoCheck { get; private set; }

    public bool AutoInstall { get; private set; }

    public bool IsMetered
    {
        get
        {
            try
            {
                return NetworkInformation.GetInternetConnectionProfile()?.GetConnectionCost() is { } cost
                    && (cost.NetworkCostType is NetworkCostType.Fixed or NetworkCostType.Variable || cost.Roaming || cost.OverDataLimit);
            }
            catch (COMException)
            {
                // The connection went away between the two calls.
                return false;
            }
        }
    }

    public bool CanAsk
    {
        get
        {
            if (_window is not null || App.DialogsShowing || InstallDialog.IsOpen)
            {
                return false;
            }

#if DEBUG
            // Screenshots are also taken while the session is locked.
            return true;
#else
            // Not over a full-screen program or a presentation, and not behind the lock screen.
            return SHQueryUserNotificationState(out var state) != 0 || state is QunsAcceptsNotifications or QunsQuietTime or QunsApp;
#endif
        }
    }

    public bool IsOpen => App.IsWindowOpen || _window is not null || App.DialogsShowing;

    public bool IsInstallingApp => InstallDialog.IsOpen;

    public bool IsShuttingDown => GetSystemMetrics(SmShuttingDown) != 0;

    public void AskDownload(UpdateRelease release) => _dispatcher.TryEnqueue(() => Open(() => UpdateWindow.Offer(this, release)));

    public void AskInstall(UpdateRelease release) => _dispatcher.TryEnqueue(() => Open(() => UpdateWindow.Ready(this, release)));

    public void ExitForInstaller() => _dispatcher.TryEnqueue(() => App.Instance?.ExitForInstaller());

    /// <summary>"Update now", from the settings page: asks before it closes apps.</summary>
    public async void InstallNow()
    {
        var result = await Task.Run(() => Service.InstallNowAsync(closeApps: false));
        if (result is InstallNowResult.AppsOpen)
        {
            var work = await Task.Run(Service.OpenWork);
            Open(() => UpdateWindow.CloseApps(this, work));
        }
        else if (result is InstallNowResult.InstallingApp)
        {
            Open(() => UpdateWindow.InstallingApp(this));
        }
    }

    /// <summary>Stops the download where it is and lets go of the folder.</summary>
    public void Dispose()
    {
        NetworkInformation.NetworkStatusChanged -= OnNetworkChanged;
        Service.Dispose();
        _http.Dispose();
    }

    private void OnNetworkChanged(object sender) => Service.Wake();

    private void Open(Func<UpdateWindow> create)
    {
        if (_window is not null)
        {
            _window.Activate();
            return;
        }

        var window = create();
        _window = window;
        window.Closed += (_, _) =>
        {
            _window = null;
            Service.Wake();
            App.Instance?.ExitIfIdle();
        };
        window.Activate();
    }

    private const int SmShuttingDown = 0x2000;

    [DllImport("user32.dll", ExactSpelling = true)]
    private static extern int GetSystemMetrics(int index);

#if !DEBUG
    private const int QunsAcceptsNotifications = 5;
    private const int QunsQuietTime = 6;
    private const int QunsApp = 7;

    [DllImport("shell32.dll", ExactSpelling = true)]
    private static extern int SHQueryUserNotificationState(out int state);
#endif
}
