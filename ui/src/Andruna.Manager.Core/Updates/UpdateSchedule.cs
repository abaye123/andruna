namespace Andruna.Manager.Core.Updates;

/// <summary>When the updater asks GitHub, asks the user, and tries again.</summary>
public static class UpdateSchedule
{
    /// <summary>Between two automatic checks, give or take a tenth.</summary>
    public static readonly TimeSpan CheckInterval = TimeSpan.FromHours(24);

    /// <summary>A start of the program checks too, but not more often than this.</summary>
    public static readonly TimeSpan StartInterval = TimeSpan.FromHours(1);

    /// <summary>After "Later", the same version is asked about again this much later.</summary>
    public static readonly TimeSpan AskInterval = TimeSpan.FromHours(24);

    private static readonly TimeSpan FirstCheckRetry = TimeSpan.FromMinutes(15);

    private static readonly TimeSpan[] DownloadRetries =
    [
        TimeSpan.FromSeconds(15), TimeSpan.FromMinutes(1), TimeSpan.FromMinutes(5), TimeSpan.FromMinutes(15), TimeSpan.FromHours(1),
    ];

    /// <summary>Whether an automatic check is due; <paramref name="atStart"/> for the first look after the program started.</summary>
    public static bool IsCheckDue(UpdateState state, DateTimeOffset now, bool atStart)
    {
        // Times in the future come from a clock that was wrong then or is wrong now.
        if (state.NextCheck is not { } next || now >= next || next - now > CheckInterval * 2 || state.LastCheck > now)
        {
            return true;
        }

        return atStart && state.FailedChecks == 0 && (state.LastCheck is not { } last || now - last >= StartInterval);
    }

    /// <param name="random">0 to 1; spreads the checks of many PCs.</param>
    public static DateTimeOffset AfterSuccess(DateTimeOffset now, double random) => now + (CheckInterval * (0.9 + (0.2 * random)));

    /// <summary>After <paramref name="failures"/> failed checks in a row: 15 minutes, doubling up to a day, not before the server allows.</summary>
    public static DateTimeOffset AfterFailure(DateTimeOffset now, int failures, TimeSpan? retryAfter, double random)
    {
        var wait = FirstCheckRetry * Math.Pow(2, Math.Clamp(failures - 1, 0, 10));
        wait = wait < CheckInterval ? wait : CheckInterval;
        if (retryAfter is { } asked && asked > wait)
        {
            wait = asked < CheckInterval ? asked : CheckInterval;
        }

        return now + (wait * (1 + (0.25 * random)));
    }

    /// <summary>The wait before a broken download continues by itself.</summary>
    public static TimeSpan DownloadRetry(int failures, TimeSpan? retryAfter)
    {
        var wait = DownloadRetries[Math.Clamp(failures - 1, 0, DownloadRetries.Length - 1)];
        return retryAfter is { } asked && asked > wait ? (asked < CheckInterval ? asked : CheckInterval) : wait;
    }

    /// <summary>Whether to ask the user about <paramref name="version"/> now, unasked.</summary>
    public static bool IsAskDue(UpdateState state, string version, DateTimeOffset now) =>
        state.Skipped != version
        && (state.Asked is not { } asked || asked.Version != version || now - asked.At >= AskInterval || asked.At > now);
}

/// <summary>True once nothing has been busy for a while without a break.</summary>
public sealed class QuietGate(TimeSpan quiet)
{
    private DateTimeOffset? _since;

    public bool Observe(bool busy, DateTimeOffset now)
    {
        if (busy || now < _since)
        {
            _since = null;
            return false;
        }

        _since ??= now;
        return now - _since >= quiet;
    }
}
