namespace Andruna.Manager.Core.Reports;

/// <summary>
/// Looks now and then whether a followed issue changed (ADR 0266): one small
/// request that is the same for everybody, only while the program runs, the
/// setting is on and something is followed. Failures make it wait longer.
/// </summary>
public sealed class FollowWatcher(ReportService service, FollowStore store, Func<bool> enabled, Func<TimeSpan, CancellationToken, Task>? delay = null, Random? random = null)
{
    public static readonly TimeSpan FirstCheck = TimeSpan.FromMinutes(1);
    public static readonly TimeSpan Interval = TimeSpan.FromHours(2);
    public static readonly TimeSpan LongestWait = TimeSpan.FromHours(16);

    /// <summary>100 issues each: what a long absence may have missed.</summary>
    public const int MaxPages = 5;

    private readonly Func<TimeSpan, CancellationToken, Task> _delay = delay ?? Task.Delay;
    private readonly Random _random = random ?? Random.Shared;
    private readonly SemaphoreSlim _one = new(1, 1);
    private string? _etag;
    private int _failures;
    private TimeSpan? _retryAfter;
    private CancellationTokenSource _wake = new();

    /// <summary>Followed issues with news since the last look, on some thread of the pool.</summary>
    public event EventHandler<IReadOnlyList<int>>? News;

    /// <summary>The setting changed: do not wait for the next time.</summary>
    public void Wake() => Interlocked.Exchange(ref _wake, new CancellationTokenSource()).Cancel();

    /// <summary>The time until the next look: about the interval, doubled with every failure, and never less than the service asked for.</summary>
    public TimeSpan NextWait()
    {
        var wait = Interval * Math.Pow(2, Math.Min(_failures, 10));
        wait = wait > LongestWait ? LongestWait : wait;
        // Not all at the same moment after a power cut.
        wait *= 0.8 + (0.4 * _random.NextDouble());
        return _retryAfter is { } asked && asked > wait ? (asked < LongestWait ? asked : LongestWait) : wait;
    }

    public async Task RunAsync(CancellationToken cancel)
    {
        var wait = FirstCheck;
        while (true)
        {
            using (var either = CancellationTokenSource.CreateLinkedTokenSource(cancel, Volatile.Read(ref _wake).Token))
            {
                try
                {
                    await _delay(wait, either.Token).ConfigureAwait(false);
                }
                catch (OperationCanceledException) when (!cancel.IsCancellationRequested)
                {
                }
            }

            if (enabled())
            {
                await CheckAsync(cancel).ConfigureAwait(false);
            }

            wait = NextWait();
        }
    }

    /// <summary>One look; false when it did not work. Without a followed issue nothing is asked.</summary>
    public async Task<bool> CheckAsync(CancellationToken cancel = default)
    {
        var followed = store.All().Where(i => i.Followed).ToList();
        if (followed.Count == 0)
        {
            return true;
        }

        await _one.WaitAsync(cancel).ConfigureAwait(false);
        try
        {
            var since = store.Checked ?? followed.Min(i => i.Added);
            var rows = new Dictionary<int, IssueRow>();
            DateTimeOffset? until = null;
            string? etag = null;
            for (var page = 1; page <= MaxPages; page++)
            {
                var answer = await service.ActivityAsync(page, page == 1 ? _etag : null, cancel).ConfigureAwait(false);
                if (!answer.Ok)
                {
                    _failures++;
                    _retryAfter = answer.RetryAfter;
                    return false;
                }

                if (answer.NotModified)
                {
                    break;
                }

                var found = answer.Value!;
                if (page == 1)
                {
                    etag = answer.ETag;
                    until = found.Issues.Max(i => i.Updated);
                }

                foreach (var row in found.Issues)
                {
                    // The list may move between two pages: the first word is the newest.
                    rows.TryAdd(row.Number, row);
                }

                if (!found.More || found.Oldest is not { } oldest || oldest <= since)
                {
                    break;
                }
            }

            (_failures, _retryAfter) = (0, null);
            var news = store.Observe(rows.Values, until);

            // Only now: a look that broke off in the middle starts over.
            _etag = etag ?? _etag;
            if (news.Count > 0)
            {
                News?.Invoke(this, news);
            }

            return true;
        }
        finally
        {
            _one.Release();
        }
    }
}
