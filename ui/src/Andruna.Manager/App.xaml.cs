using System.Diagnostics;
using System.Globalization;
using System.Reflection;
using System.Runtime.InteropServices;
using Andruna.Manager.Core.Dialogs;
using Andruna.Manager.Core.Events;
using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Platform;
using Andruna.Manager.Core.Settings;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;
using Andruna.Manager.Localization;
using Andruna.Manager.Notifications;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using Microsoft.Windows.AppLifecycle;
using Microsoft.Windows.AppNotifications;

namespace Andruna.Manager;

/// <summary>
/// The manager process. It has a window while the user has it open, and
/// keeps running without one while sysd runs, to bridge Android
/// notifications to Windows and show the crash dialog (andruna-launch
/// starts it with <c>--background</c>). Without a window and without sysd
/// it exits.
/// </summary>
public partial class App : Application
{
    private readonly AppActivationArguments _activation;
    private MainWindow? _window;
    private DispatcherQueue _dispatcher = null!;
    private Mutex? _runningMutex;
    private CancellationTokenSource? _bridgeStop;
    private volatile bool _bridgeRunning;
    private volatile bool _dialogsRunning;
    private ToastPresenter? _toasts;
    private volatile NotificationBridge? _bridge;
    private static volatile bool _windowOpen;

    public App(AppActivationArguments activation)
    {
        _activation = activation;
        InitializeComponent();
        DispatcherShutdownMode = DispatcherShutdownMode.OnExplicitShutdown;
    }

    /// <summary>Settings file of this user.</summary>
    public static SettingsStore SettingsStore { get; } = new(DebugOverrides.SettingsPath ?? SettingsStore.DefaultPath);

    /// <summary>Settings as loaded at startup, updated by the settings page.</summary>
    public static ManagerSettings StartupSettings { get; private set; } = new();

    /// <summary>The resource language in use (he-IL or en-US).</summary>
    public static string Language { get; private set; } = Languages.English;

    public static bool IsRightToLeft => Languages.IsRightToLeft(Language);

    public static FlowDirection FlowDirection => IsRightToLeft ? FlowDirection.RightToLeft : FlowDirection.LeftToRight;

    /// <summary>The pipe of this user's sysd (another instance only in Debug builds, for screenshots).</summary>
    public static string PipeName { get; } = DebugOverrides.PipeName ?? SysdEndpoint.PipeNameForCurrentUser();

    /// <summary>
    /// The connection to andruna-sysd of this user and session, shared by the
    /// pages. It is open while the window is, which keeps sysd running.
    /// </summary>
    public static ServiceConnection Service { get; } = new(
        new SysdClient(PipeName),
        new InstalledServiceHost(AppContext.BaseDirectory, DebugOverrides.InstanceArguments));

    /// <summary>The data tree, <c>%LOCALAPPDATA%\Andruna</c>.</summary>
    public static AndrunaPaths Paths { get; } = DebugOverrides.DataRoot is { } root ? new AndrunaPaths(root) : AndrunaPaths.ForCurrentUser();

    public static IAppLauncher Launcher { get; } = new LaunchExecutable(AppContext.BaseDirectory, DebugOverrides.InstanceArguments);

    public static StartMenu StartMenu { get; } = DebugOverrides.DataRoot is { } devRoot
        ? new StartMenu(Path.Combine(devRoot, "start-menu"), Path.Combine(AppContext.BaseDirectory, LaunchExecutable.ExecutableName), DebugOverrides.InstanceArguments)
        : StartMenu.ForCurrentUser(AppContext.BaseDirectory);

    public static AppPageServices AppPageServices => new(Paths, Launcher, StartMenu, Language, InstallerReports, Identity.Version);

    // Static initializers run in the order they are written: ReportEndpoint
    // and ReportHttpClient come before InstallerReports, which uses them.

    /// <summary>The report worker (ADR 0161), or null: then "Send report" is hidden.</summary>
    public static Core.Diagnostics.ReportEndpointConfig? ReportEndpoint { get; } = DebugOverrides.ReportEndpoint;

    /// <summary>Whether saved files stay out of File Explorer (Debug builds, end-to-end tests).</summary>
    public static bool NoShell => DebugOverrides.NoShell;

    private static readonly Lazy<HttpClient> ReportHttpClient = new(Core.Diagnostics.ReportClient.NewHttpClient);

    /// <summary>The HTTP client of "Send report", created on the first send.</summary>
    public static HttpClient ReportHttp => ReportHttpClient.Value;

    /// <summary>
    /// The automatic report sent when the user changes an app's "installed
    /// from Google Play" setting (ADR 0174); kept and tried again at the next
    /// start when the network fails.
    /// </summary>
    public static Core.Diagnostics.InstallerReportQueue InstallerReports { get; } = new(
        Path.Combine(Paths.Diagnostics, "installer-reports.jsonl"),
        ReportEndpoint is { } endpoint ? new Core.Diagnostics.ReportClient(ReportHttp, endpoint) : null);

    /// <summary>How often the manager checks that its sysd connection is still open.</summary>
    private static readonly TimeSpan KeepAliveInterval = TimeSpan.FromSeconds(10);

    public static AppIdentity Identity { get; } = new(
        typeof(App).Assembly.GetCustomAttribute<AssemblyInformationalVersionAttribute>()?.InformationalVersion.Split('+')[0] ?? "0.0.0",
        RuntimeInformation.ProcessArchitecture switch
        {
            Architecture.Arm64 => "ARM64",
            Architecture.X64 => "x64",
            var other => other.ToString(),
        });

    public static App? Instance => Current as App;

    public static MainWindow? MainWindow => Instance?._window;

    /// <summary>Whether the user has the main window open; readable from any thread.</summary>
    internal static bool IsWindowOpen => _windowOpen;

    /// <summary>Automatic updates (ADR 0193), or null in a copy that was not installed.</summary>
    internal static UpdatePresenter? Updates { get; private set; }

    /// <summary>Sending reports and following them (ADR 0266), or null without a report worker.</summary>
    internal static ReportPresenter? Reports { get; private set; }

    /// <summary>A client of its own for the event stream (its connection does not keep sysd running).</summary>
    public static SysdClient NewEventsClient() => new(PipeName, callTimeout: TimeSpan.FromSeconds(5));

    /// <summary>Whether any system dialog (permission request, crash dialog) is open.</summary>
    internal static bool DialogsShowing => CrashPresenter.AnyShowing || DialogPresenter.AnyShowing || _locationChoices > 0;

    /// <summary>Location choices open from windows' location indicators.</summary>
    private static int _locationChoices;

    protected override void OnLaunched(LaunchActivatedEventArgs args)
    {
        _dispatcher = DispatcherQueue.GetForCurrentThread();
        StartupSettings = SettingsStore.Load();
        Language = Languages.Resolve(StartupSettings.Language, Languages.WindowsPreferred());
        Loc.Strings = new ResourceStrings(Language);
        var culture = CultureInfo.GetCultureInfo(Language);
        CultureInfo.DefaultThreadCurrentUICulture = culture;
        CultureInfo.CurrentUICulture = culture;

        // andruna-launch checks this mutex to see whether the manager runs.
        _runningMutex = new Mutex(false, $@"Local\Andruna.Manager.{SysdEndpoint.CurrentUserSid().Value}{DebugOverrides.InstanceSuffix}");

        _toasts = new ToastPresenter(Language);
        _toasts.Invoked += (_, n) => _dispatcher.TryEnqueue(() => OpenFromNotification(n));
        AppInstance.GetCurrent().Activated += (_, a) => _dispatcher.TryEnqueue(() => HandleActivation(a, redirected: true));

        // Before the window: its pages show the updater's state.
        Updates = UpdatePresenter.Start(_dispatcher);
        Reports = ReportPresenter.Start(_dispatcher, StartupSettings.CheckFollowedReports);

        HandleActivation(_activation, redirected: false);

        // Installer reports a failed network kept: tried again now (ADR 0174).
        _ = Task.Run(async () =>
        {
            try
            {
                await InstallerReports.FlushAsync().ConfigureAwait(false);
            }
            catch (IOException)
            {
                // The queue stays for the next start.
            }
        });
    }

    /// <summary>Opens the window (or brings it forward) for a request.</summary>
    public void Show(LaunchRequest request)
    {
        if (_window is null)
        {
            _windowOpen = true;
            _window = new MainWindow(request);
            _window.Closed += (_, _) => OnWindowClosed();
            _window.Activate();
            Service.StartKeepAlive(KeepAliveInterval);
        }
        else
        {
            _window.Open(request);
            _window.BringToFront();
        }

        if (request.InstallFile is { } file)
        {
            _window.ShowInstall(file);
        }

        EnsureBridge();
    }

    /// <summary>Starts a new instance on the settings page and ends this one.</summary>
    public static void Restart()
    {
        var exe = Environment.ProcessPath;
        AppInstance.GetCurrent().UnregisterKey();
        Updates?.Dispose();
        if (exe is not null)
        {
            Process.Start(new ProcessStartInfo(exe, "--page settings") { UseShellExecute = false });
        }

        Current.Exit();
    }

    private void HandleActivation(AppActivationArguments activation, bool redirected)
    {
        switch (activation.Kind)
        {
            case ExtendedActivationKind.AppNotification when activation.Data is AppNotificationActivatedEventArgs n:
                OpenFromNotification(n);
                EnsureBridge();
                ExitIfIdle();
                break;
            default:
                var args = redirected && activation.Data is Windows.ApplicationModel.Activation.ILaunchActivatedEventArgs launch
                    ? LaunchRequest.SplitCommandLine(launch.Arguments)
                    : Environment.GetCommandLineArgs().Skip(1).ToList();
                var request = LaunchRequest.Parse(args);
                if (request.ChooseLocation is { } package)
                {
                    ChooseLocation(package, request.Label);
                    EnsureBridge();
                }
                else if (request.Background && request.InstallFile is null)
                {
                    EnsureBridge();
                    ExitIfIdle();
                }
                else
                {
                    Show(request);
                }

                break;
        }
    }

    /// <summary>What sysd knows of the app's location, for the picker; null when it does not answer.</summary>
    internal static async Task<LocationSettings?> LocationSettingsAsync(string package)
    {
        using var client = new SysdClient(PipeName, callTimeout: TimeSpan.FromSeconds(10));
        var r = await client.GetLocationSettingsAsync(package);
        return r.IsOk ? r.Value : null;
    }

    /// <summary>
    /// The manual location choice for one app, from its window's location
    /// indicator (ADR 0136, ADR 0145), without the main window. The chosen
    /// location reaches the app at once (sysd tells its listeners, ADR 0153).
    /// </summary>
    private void ChooseLocation(string package, string? label)
    {
        _locationChoices++;
        var picker = new LocationPickerWindow(string.IsNullOrWhiteSpace(label) ? package : label, LocationSettingsAsync(package), async (location, allApps) =>
        {
            try
            {
                if (location is not null)
                {
                    using var client = new SysdClient(PipeName, callTimeout: TimeSpan.FromSeconds(10));
                    var r = await client.SetManualLocationAsync(allApps ? string.Empty : package, location);
                    if (!r.IsOk)
                    {
                        Debug.WriteLine($"Andruna: the location choice for {package} was not saved: {r.ErrorCode}");
                    }
                }
            }
            catch (Exception e)
            {
                // An async void callback: nothing above it would see this.
                Debug.WriteLine($"Andruna: the location choice for {package} failed: {e.Message}");
            }
            finally
            {
                _locationChoices--;
                ExitIfIdle();
            }
        });
        // In front of the app whose indicator was clicked, with the keyboard:
        // sysd passed this process the right to the foreground with the
        // click (ADR 0172), as for a permission dialog.
        NativeWindow.KeepOnTop(picker);
        picker.Activate();
        NativeWindow.SetForeground(picker);
    }

    /// <summary>A notification click: the notification's content intent, or the app (ADR 0187).</summary>
    private void OpenFromNotification(AppNotificationActivatedEventArgs activation)
    {
        var arguments = activation.Argument;
        if (NotificationBridge.PressedAction(arguments, new Dictionary<string, string>(activation.UserInput)) is { } press)
        {
            _bridge?.Restore(press);
            if (press.Complete && !Launcher.TryPress(press, out _))
            {
                Show(new LaunchRequest("app", press.Package));
            }

            return;
        }

        if (NotificationBridge.TargetToOpen(arguments) is var (package, notification)
            && !(notification is null
                ? Launcher.TryOpen(package, null, out _)
                : Launcher.TryClick(package, notification, out _)))
        {
            Show(new LaunchRequest("app", package));
        }
    }

    /// <summary>
    /// Starts, once per process, the notification bridge (the event stream)
    /// and the system dialog host (sysd's dialog queue, ADR 0070).
    /// </summary>
    private void EnsureBridge()
    {
        if (_bridgeRunning || _dialogsRunning)
        {
            return;
        }

        _bridgeRunning = true;
        _dialogsRunning = true;
        _bridgeStop = new CancellationTokenSource();
        var stop = _bridgeStop.Token;

        var labels = new LabelCache(PipeName, Language);
        var crashes = new CrashPresenter(_dispatcher);
        var sink = new NotificationBridge(_toasts!, crashes, labels.LabelOf, Loc.Strings);
        _bridge = sink;

        var waiter = NewEventsClient();
        var reporter = NewEventsClient();
        var dialogs = new DialogPump(waiter, reporter, new DialogPresenter(_dispatcher), Loc.Strings, Language, packages: reporter);
        _dispatcher.TryEnqueue(DispatcherQueuePriority.Low, PermissionWindow.WarmUp);
        _ = Task.Run(async () =>
        {
            try
            {
                var end = await dialogs.RunAsync(() => _window is not null || DialogsShowing, stop);

                // A sysd without the dialog queue: crash dialogs come from the event stream.
                sink.CrashesFromEvents = end == EventPumpEnd.Unsupported;
                if (end == EventPumpEnd.Unsupported)
                {
                    return;
                }

                await dialogs.ReportsDone;
            }
            finally
            {
                waiter.Dispose();
                reporter.Dispose();
                _dialogsRunning = false;
                _dispatcher.TryEnqueue(ExitIfIdle);
            }
        });

        var client = NewEventsClient();
        var pump = new EventPump(client, sink);
        _ = Task.Run(async () =>
        {
            try
            {
                await pump.RunAsync(() => _window is not null || DialogsShowing, stop);
            }
            finally
            {
                client.Dispose();
                _bridge = null;
                _bridgeRunning = false;
                _dispatcher.TryEnqueue(ExitIfIdle);
            }
        });
    }

    private void OnWindowClosed()
    {
        _window = null;
        _windowOpen = false;
        Service.StopKeepAlive();

        // The window's connection kept sysd running; without the window,
        // sysd may exit when no app runs, and this process with it.
        (Service.Client as SysdClient)?.Disconnect();
        ExitIfIdle();
    }

    /// <summary>
    /// Ends the process when there is no window, no dialog and the bridge has
    /// ended, unless an update waits for just that: it is installed then. A
    /// download stops here, and the next start continues it. A report on its
    /// way is sent first.
    /// </summary>
    public void ExitIfIdle()
    {
        if (_window is null && !DialogsShowing && !_bridgeRunning && !_dialogsRunning
            && Reports is not { Flow.IsRunning: true }
            && Updates is not ({ IsAsking: true } or { Service.HoldsProcess: true }))
        {
            End();
        }
    }

    /// <summary>The installer of an update runs: it replaces this program's files.</summary>
    internal void ExitForInstaller() => End();

    private void End()
    {
        _bridgeStop?.Cancel();
        Updates?.Dispose();
        _runningMutex?.Dispose();
        Exit();
    }
}

/// <summary>
/// Labels of installed apps for notifications and crash dialogs, asked from
/// sysd on a short connection the first time a package is seen.
/// </summary>
internal sealed class LabelCache(string pipeName, string locale)
{
    private readonly Dictionary<string, string> _labels = new(StringComparer.Ordinal);
    private readonly Lock _lock = new();

    public string? LabelOf(string package)
    {
        lock (_lock)
        {
            if (_labels.TryGetValue(package, out var known))
            {
                return known;
            }
        }

        using var client = new SysdClient(pipeName, callTimeout: TimeSpan.FromSeconds(2));
        var r = client.ListPackageInfoAsync(locale).GetAwaiter().GetResult();
        lock (_lock)
        {
            foreach (var p in r.Value ?? [])
            {
                _labels[p.Package] = string.IsNullOrWhiteSpace(p.Label) ? p.Package : p.Label;
            }

            return _labels.GetValueOrDefault(package);
        }
    }
}
