using System.Diagnostics;
using Andruna.Manager.Core.Diagnostics;
using Andruna.Manager.Core.Reports;
using Andruna.Manager.Core.ViewModels;
using Andruna.Manager.Localization;
using Microsoft.UI.Dispatching;

namespace Andruna.Manager;

/// <summary>
/// What of the reports lives as long as the program (ADR 0266): the report
/// on its way, the issues of this user, and the rare check whether one of
/// them changed.
/// </summary>
internal sealed class ReportPresenter
{
    private volatile bool _checking;

    private ReportPresenter(DispatcherQueue dispatcher, ReportEndpointConfig endpoint, bool checking)
    {
        _checking = checking;
        void Post(Action action) => dispatcher.TryEnqueue(() => action());
        Store = new FollowStore(Path.Combine(App.Paths.Diagnostics, "my-reports.json"));
        Service = new ReportService(App.ReportHttp, endpoint);
        Flow = new ReportSendFlow(App.ReportHttp, endpoint, Service, Store, Loc.Strings, Post);
        Drafts = new IssueDrafts(Service, Store, Loc.Strings);
        // The window may be closed since: then the program ends now.
        Flow.Ended += (_, _) => App.Instance?.ExitIfIdle();
        Watcher = new FollowWatcher(Service, Store, () => _checking);
        News = new ReportNewsViewModel(Store, Watcher, Loc.Strings, Post);
    }

    public FollowStore Store { get; }

    public ReportService Service { get; }

    public ReportSendFlow Flow { get; }

    public IssueDrafts Drafts { get; }

    public FollowWatcher Watcher { get; }

    public ReportNewsViewModel News { get; }

    /// <summary>Null without a report worker.</summary>
    public static ReportPresenter? Start(DispatcherQueue dispatcher, bool checking)
    {
        if (App.ReportEndpoint is not { } endpoint)
        {
            return null;
        }

        var presenter = new ReportPresenter(dispatcher, endpoint, checking);
        _ = Task.Run(async () =>
        {
            try
            {
                await presenter.Watcher.RunAsync(CancellationToken.None).ConfigureAwait(false);
            }
            catch (Exception e)
            {
                // Without the check everything else goes on; the next start tries again.
                Trace.WriteLine($"Andruna: the check of followed reports stopped: {e}");
            }
        });
        return presenter;
    }

    /// <summary>The setting changed.</summary>
    public void SetChecking(bool on)
    {
        _checking = on;
        if (on)
        {
            Watcher.Wake();
        }
    }
}
