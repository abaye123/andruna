using System.Diagnostics;
using System.Globalization;
using Andruna.Manager.Core.Diagnostics;
using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Mvvm;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Core.Reports;

/// <summary>What sending a report does now.</summary>
public enum SendStep
{
    Idle,
    Preparing,
    CheckingFiles,
    SendingReport,
    SendingPictures,
    SendingFiles,

    /// <summary>The connection or the service is away; it goes on by itself.</summary>
    Waiting,
    Finishing,
}

/// <summary>What became of the installation files.</summary>
public enum FilesResult
{
    /// <summary>None were asked for.</summary>
    None,
    Sent,

    /// <summary>Some arrived.</summary>
    Partial,

    /// <summary>One could not be read on this PC.</summary>
    Unreadable,

    /// <summary>The service has no room for them now.</summary>
    NoRoom,

    /// <summary>The service does not take them.</summary>
    NotAccepted,

    /// <summary>The service or the connection failed too often, or the time for them ran out.</summary>
    Failed,

    /// <summary>The user stopped them, and the service said that what had arrived is deleted.</summary>
    Cancelled,

    /// <summary>The user stopped them, and whether something of them is still there is not known.</summary>
    Stopped,
}

/// <summary>How sending a report ended.</summary>
public sealed record SendOutcome(SendResult Report, FilesResult Files)
{
    /// <summary>The user stopped it before the report was filed; <see cref="MayHaveArrived"/>: while it was on its way.</summary>
    public bool Cancelled { get; init; }

    public bool MayHaveArrived { get; init; }

    public IReadOnlyList<string> Arrived { get; init; } = [];

    public IReadOnlyList<string> Missing { get; init; } = [];
}

/// <summary>All that one report sends.</summary>
/// <param name="Payload">Makes the report; not on the user interface's thread.</param>
/// <param name="Pictures">The pictures that follow it.</param>
/// <param name="Apks">The installation files the user ticked, or none.</param>
/// <param name="Offer">What the service takes of them.</param>
/// <param name="Secret">The proof that the report is the user's.</param>
/// <param name="Title">How the report center calls it until it has asked.</param>
public sealed record SendRequest(
    Func<ReportPayload> Payload,
    IReadOnlyList<ReportPicture> Pictures,
    IReadOnlyList<string> Apks,
    FilesOffer? Offer,
    ReplySecret Secret,
    string Title);

/// <summary>
/// Sends a report step by step and says at any time what it does, how far
/// it is and what it waits for (ADR 0266). The report is filed first, then
/// its pictures and its installation files follow: nothing that fails later
/// loses it. One for the whole run of the program, so leaving the page or
/// closing the window does not stop it.
/// </summary>
public sealed class ReportSendFlow : ObservableObject
{
    /// <summary>How often in a row the service may fail, or a filter may block, before the files are given up.</summary>
    public const int MaxStrikes = 8;

    private static readonly int[] Waits = [2, 5, 10, 20, 30, 60];

    private readonly HttpClient _http;
    private readonly ReportEndpointConfig _endpoint;
    private readonly ReportService _service;
    private readonly FollowStore? _follows;
    private readonly IStrings _strings;
    private readonly Action<Action> _post;
    private readonly Func<TimeSpan, CancellationToken, Task> _delay;
    private readonly Lock _lock = new();
    private CancellationTokenSource? _cancel;
    private CancellationTokenSource? _wait;
    private View _view = new(SendStep.Idle);
    private View _latest = new(SendStep.Idle);
    private bool _posted;

    private sealed record View(SendStep Step)
    {
        public long Done { get; init; }

        public long Total { get; init; }

        public int File { get; init; }

        public int Files { get; init; }

        public int? Issue { get; init; }

        public SendFailure Why { get; init; }

        public bool Stopping { get; init; }
    }

    /// <param name="post">Runs an action on the user interface's thread.</param>
    public ReportSendFlow(HttpClient http, ReportEndpointConfig endpoint, ReportService service, FollowStore? follows, IStrings strings, Action<Action> post, Func<TimeSpan, CancellationToken, Task>? delay = null)
    {
        (_http, _endpoint, _service, _follows, _strings, _post) = (http, endpoint, service, follows, strings, post);
        _delay = delay ?? Task.Delay;
    }

    /// <summary>Raised on the user interface's thread when a report ended; <see cref="Outcome"/> has it.</summary>
    public event EventHandler? Ended;

    /// <summary>How the last report ended, until the page showed it.</summary>
    public SendOutcome? Outcome { get; private set; }

    /// <summary>From any thread.</summary>
    public bool IsRunning
    {
        get
        {
            lock (_lock)
            {
                return _cancel is not null;
            }
        }
    }

    public SendStep Step => _view.Step;

    /// <summary>What it does now, in words.</summary>
    public string StepText => _view switch
    {
        { Stopping: true } => _strings.Get("SendStepStopping"),
        { Step: SendStep.Preparing } => _strings.Get("SendStepPreparing"),
        { Step: SendStep.CheckingFiles } => _strings.Get("SendStepChecking"),
        { Step: SendStep.SendingReport } => _strings.Get("SendStepReport"),
        { Step: SendStep.SendingPictures } => _strings.Get("SendStepPictures"),
        { Step: SendStep.SendingFiles } v => _strings.Format("SendStepFiles", v.File, v.Files),
        { Step: SendStep.Waiting, Why: SendFailure.Network or SendFailure.Timeout } => _strings.Get("SendStepWaitingNetwork"),
        { Step: SendStep.Waiting } => _strings.Get("SendStepWaitingService"),
        { Step: SendStep.Finishing } => _strings.Get("SendStepFinishing"),
        _ => string.Empty,
    };

    /// <summary>How much of it is done: "12% - 60 MB of 500 MB"; empty when that is not known.</summary>
    public string AmountText => IsIndeterminate || _view.Step == SendStep.Idle ? string.Empty
        : _strings.Format("SendStepAmount", string.Create(CultureInfo.InvariantCulture, $"{Math.Floor(Percent):0}%"), Size(_view.Done), Size(_view.Total));

    /// <summary>Once the report is filed: its number, and that the rest is not needed for it to count.</summary>
    public string FiledText => _view.Issue is { } n ? _strings.Format("SendStepFiled", n) : string.Empty;

    public double Percent => _view.Total > 0 ? Math.Clamp(100.0 * _view.Done / _view.Total, 0, 100) : 0;

    public bool IsIndeterminate => _view.Total <= 0;

    public bool CanCancel => _view is { Stopping: false, Step: not (SendStep.Idle or SendStep.Finishing) };

    /// <summary>It waits, and the user may have it try at once.</summary>
    public bool CanRetryNow => _view is { Stopping: false, Step: SendStep.Waiting };

    private static string Size(long bytes) => "\u200E" + PackageList.FormatSize((ulong)bytes) + "\u200E";

    /// <summary>Stops; what is filed stays filed.</summary>
    public void Cancel()
    {
        lock (_lock)
        {
            _cancel?.Cancel();
        }
    }

    /// <summary>Ends the wait for the connection.</summary>
    public void RetryNow()
    {
        lock (_lock)
        {
            _wait?.Cancel();
        }
    }

    /// <summary>The page has shown <see cref="Outcome"/>.</summary>
    public void Forget() => Outcome = null;

    /// <summary>Sends; false when a report is on its way already. An exception of making the report comes out.</summary>
    public async Task<bool> SendAsync(SendRequest request)
    {
        CancellationToken cancel;
        lock (_lock)
        {
            if (_cancel is not null)
            {
                return false;
            }

            _cancel = new CancellationTokenSource();
            cancel = _cancel.Token;
        }

        SendOutcome? outcome = null;
        Show(new View(SendStep.Preparing));
        try
        {
            outcome = await Task.Run(() => RunAsync(request, cancel), CancellationToken.None).ConfigureAwait(false);
        }
        finally
        {
            lock (_lock)
            {
                _cancel.Dispose();
                _cancel = null;
            }

            _post(() =>
            {
                Outcome = outcome;
                Show(new View(SendStep.Idle));
                if (outcome is not null)
                {
                    Ended?.Invoke(this, EventArgs.Empty);
                }
            });
        }

        return true;
    }

    private async Task<SendOutcome> RunAsync(SendRequest request, CancellationToken cancel)
    {
        var step = SendStep.Preparing;
        InstallationFiles? files = null;
        var filesResult = request.Apks.Count == 0 ? FilesResult.None : request.Offer is null ? FilesResult.NotAccepted : FilesResult.Sent;
        IReadOnlyList<string> names = InstallationFiles.List(request.Apks).Select(f => f.Name).ToList();
        SendResult? filed = null;
        SendOutcome End(FilesResult result, IReadOnlyList<string>? arrived = null, SendResult? report = null) => new(report ?? filed!, result)
        {
            Arrived = arrived ?? [],
            Missing = names.Except(arrived ?? []).ToList(),
        };

        try
        {
            var payload = request.Payload() with { Reporter = request.Secret.Hash, RequestId = request.Secret.RequestId, InstallationFiles = null };
            if (filesResult == FilesResult.Sent)
            {
                step = SendStep.CheckingFiles;
                var total = InstallationFiles.List(request.Apks).Sum(f => f.Size);
                Show(new View(step) { Total = total });
                try
                {
                    files = await InstallationFiles.OpenAsync(request.Apks, request.Offer!.PartBytes, done => Show(new View(step) { Done = done, Total = total }), cancel).ConfigureAwait(false);
                    payload = payload with { InstallationFiles = files.Announced };
                }
                catch (Exception e) when (e is IOException or UnauthorizedAccessException)
                {
                    // The report matters more than its files.
                    filesResult = FilesResult.Unreadable;
                }
            }

            step = SendStep.SendingReport;
            Show(new View(step));
            var sent = await new ReportClient(_http, _endpoint).SendAsync(
                payload,
                request.Pictures,
                cancel,
                answer =>
                {
                    filed = answer;
                    step = SendStep.SendingPictures;
                    // An older service knows no proof: then there is none to show later.
                    _follows?.AddSent(answer.Issue!.Value, request.Title, answer.Comments is null ? null : request.Secret.Value, answer.CommentId, answer.Comments);
                    if (request.Pictures.Count > 0)
                    {
                        Show(new View(step) { Issue = answer.Issue });
                    }
                },
                (done, total) => Show(new View(SendStep.SendingPictures) { Issue = filed?.Issue, Done = done, Total = total })).ConfigureAwait(false);
            if (!sent.Ok)
            {
                return End(FilesResult.None, report: sent);
            }

            filed = sent;
            if (files is null)
            {
                return End(filesResult, report: sent);
            }

            if (sent.FilesTicket is not { } ticket)
            {
                return End(
                    sent.FilesError switch
                    {
                        "too_large" or "too_many" or "storage_full" => FilesResult.NoRoom,
                        "storage_failed" => FilesResult.Failed,
                        _ => FilesResult.NotAccepted,
                    },
                    report: sent);
            }

            var (result, arrived) = await UploadAsync(ticket, files, sent.Issue!.Value, cancel).ConfigureAwait(false);
            return End(result, names.Where((_, i) => i < arrived.Count && arrived[i]).ToList(), sent);
        }
        catch (OperationCanceledException) when (cancel.IsCancellationRequested)
        {
            return filed is not null
                ? End(request.Apks.Count > 0 ? FilesResult.Stopped : FilesResult.None)
                : new SendOutcome(new SendResult(SendFailure.Timeout), FilesResult.None) { Cancelled = true, MayHaveArrived = step == SendStep.SendingReport };
        }
        finally
        {
            files?.Dispose();
        }
    }

    private async Task<(FilesResult Result, IReadOnlyList<bool> Arrived)> UploadAsync(string ticket, InstallationFiles files, int issue, CancellationToken cancel)
    {
        var view = new View(SendStep.SendingFiles) { Issue = issue, File = 1, Files = files.Announced.Count, Total = files.TotalBytes };
        try
        {
            // A file that arrived damaged is sent a second time, not for ever.
            for (var again = false; ; again = true)
            {
                var (state, failed) = await UntilAnsweredAsync(() => _service.UploadStateAsync(ticket, cancel), view, cancel).ConfigureAwait(false);
                if (state is null)
                {
                    return (failed, []);
                }

                if (state.Finished)
                {
                    return Result(state.Files.Select(f => f.Stored).ToList());
                }

                var gaveUp = false;
                long done = 0;
                for (var i = 0; i < files.Announced.Count && !gaveUp; i++)
                {
                    var (stored, parts) = i < state.Files.Count ? state.Files[i] : (false, new HashSet<int>());
                    for (var p = 1; p <= files.Parts(i); p++)
                    {
                        var (handle, offset, length) = files.Part(i, p);
                        var before = done;
                        done += length;
                        view = view with { File = i + 1, Done = stored || parts.Contains(p) ? done : before };
                        Show(view);
                        if (stored || parts.Contains(p))
                        {
                            continue;
                        }

                        var (index, part, shown) = (i, p, view);
                        (var ok, failed) = await UntilAnsweredAsync(
                            () => _service.PartAsync(ticket, index, part, handle, offset, length, n => Show(shown with { Done = before + n }), cancel),
                            view,
                            cancel).ConfigureAwait(false);
                        if (ok is null)
                        {
                            gaveUp = true;
                            break;
                        }
                    }
                }

                view = view with { Done = done };
                var finishing = view with { Step = SendStep.Finishing, Total = 0 };
                Show(finishing);
                var partial = gaveUp || again;
                // Not cancelled any more: the answer says what arrived.
                var answer = await UntilFinishedAsync(ticket, partial, finishing, cancel).ConfigureAwait(false);
                if (answer.Value is { } arrived)
                {
                    return Result(arrived);
                }

                if (partial || answer.Error != "incomplete")
                {
                    return (FilesResult.Failed, []);
                }
            }
        }
        catch (OperationCanceledException) when (cancel.IsCancellationRequested)
        {
            Show(view with { Stopping = true, Total = 0 });
            var stopped = await _service.CancelUploadAsync(ticket, CancellationToken.None).ConfigureAwait(false);
            if (stopped.Value is [false])
            {
                // It had ended already.
                var state = await _service.UploadStateAsync(ticket, CancellationToken.None).ConfigureAwait(false);
                if (state.Value is { Finished: true } s)
                {
                    return Result(s.Files.Select(f => f.Stored).ToList());
                }
            }

            return (stopped.Value is [true] ? FilesResult.Cancelled : FilesResult.Stopped, []);
        }
        catch (FileReadException)
        {
            await _service.CancelUploadAsync(ticket, CancellationToken.None).ConfigureAwait(false);
            return (FilesResult.Unreadable, []);
        }
    }

    private static (FilesResult Result, IReadOnlyList<bool> Arrived) Result(IReadOnlyList<bool> arrived) =>
        (arrived.All(a => a) ? FilesResult.Sent : arrived.Any(a => a) ? FilesResult.Partial : FilesResult.Failed, arrived);

    private async Task<ServiceAnswer<IReadOnlyList<bool>>> UntilFinishedAsync(string ticket, bool partial, View view, CancellationToken cancel)
    {
        ServiceAnswer<IReadOnlyList<bool>>? last = null;
        await UntilAnsweredAsync(async () => last = await _service.FinishUploadAsync(ticket, partial, CancellationToken.None).ConfigureAwait(false), view, cancel).ConfigureAwait(false);
        return last!;
    }

    /// <summary>
    /// Asks until there is an answer that asking again would not change. A
    /// lost connection is waited for as long as the user likes; a service that
    /// fails, or a page of a filter in its place, only a few times.
    /// </summary>
    private async Task<(T? Value, FilesResult Failed)> UntilAnsweredAsync<T>(Func<Task<ServiceAnswer<T>>> ask, View view, CancellationToken cancel)
        where T : class
    {
        var strikes = 0;
        for (var turn = 0; ; turn++)
        {
            cancel.ThrowIfCancellationRequested();
            var answer = await ask().ConfigureAwait(false);
            if (answer.Ok)
            {
                return (answer.Value, FilesResult.None);
            }

            var offline = answer.Failure is SendFailure.Network or SendFailure.Timeout;
            var passing = offline || answer.Failure is SendFailure.Server or SendFailure.Blocked or SendFailure.TooMany || answer.Error == "in_progress";
            if (!passing || (!offline && ++strikes >= MaxStrikes))
            {
                return (null, FilesResult.Failed);
            }

            var wait = TimeSpan.FromSeconds(Waits[Math.Min(turn, Waits.Length - 1)]);
            wait = answer.RetryAfter is { } asked && asked > wait ? asked : wait;
            Show(view with { Step = SendStep.Waiting, Why = answer.Failure });
            await WaitAsync(wait < TimeSpan.FromHours(1) ? wait : TimeSpan.FromHours(1), cancel).ConfigureAwait(false);
            Show(view);
        }
    }

    private async Task WaitAsync(TimeSpan time, CancellationToken cancel)
    {
        using var wait = CancellationTokenSource.CreateLinkedTokenSource(cancel);
        lock (_lock)
        {
            _wait = wait;
        }

        try
        {
            await _delay(time, wait.Token).ConfigureAwait(false);
        }
        catch (OperationCanceledException) when (!cancel.IsCancellationRequested)
        {
        }
        finally
        {
            lock (_lock)
            {
                _wait = null;
            }
        }
    }

    /// <summary>Shows the newest state; while the user interface is busy, those between are skipped.</summary>
    private void Show(View view)
    {
        lock (_lock)
        {
            _latest = view;
            if (_posted)
            {
                return;
            }

            _posted = true;
        }

        _post(() =>
        {
            lock (_lock)
            {
                _posted = false;
                _view = _latest;
            }

            OnPropertyChanged(string.Empty);
        });
    }
}
