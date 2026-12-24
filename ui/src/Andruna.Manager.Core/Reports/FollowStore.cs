using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace Andruna.Manager.Core.Reports;

/// <summary>
/// The proof that a report is the user's (ADR 0266): 256 random bits kept on
/// this PC. The report carries only their hash; they themselves are shown to
/// the service with a reply.
/// </summary>
public sealed record ReplySecret(string Value)
{
    public static ReplySecret New() => new(Convert.ToHexStringLower(RandomNumberGenerator.GetBytes(32)));

    public string Hash => Convert.ToHexStringLower(SHA256.HashData(Encoding.UTF8.GetBytes(Value)));

    /// <summary>
    /// Names the tries of the report to the service. The hash stands in the
    /// public issue; this does not, and says nothing about the secret.
    /// </summary>
    public string RequestId => Convert.ToHexStringLower(SHA256.HashData(Encoding.UTF8.GetBytes("request:" + Value)))[..32];
}

/// <summary>
/// The secret of the report being written. A report that is tried again as it
/// was keeps it, so the service files it once; one that was changed after a
/// try is another report, or the service would answer with the old one.
/// </summary>
public sealed class DraftSecret
{
    private object?[]? _tried;

    public ReplySecret Value { get; private set; } = ReplySecret.New();

    /// <summary>The report is sent as <paramref name="form"/>.</summary>
    public void Tried(params object?[] form) => _tried = form;

    /// <summary>The report is now <paramref name="form"/>.</summary>
    public void Changed(params object?[] form)
    {
        if (_tried is not null && !_tried.SequenceEqual(form))
        {
            Renew();
        }
    }

    public void Renew() => (Value, _tried) = (ReplySecret.New(), null);
}

/// <summary>An issue the user sent or follows, as it is kept on this PC.</summary>
public sealed record FollowedIssue(int Number)
{
    public string Title { get; init; } = string.Empty;

    /// <summary>The user sent it, or said that it is theirs.</summary>
    public bool Mine { get; init; }

    public bool Followed { get; init; }

    /// <summary>The proof for replies; null when the report was sent before there was one.</summary>
    public string? Secret { get; init; }

    /// <summary>For a crash that was already reported: the comment the user's report became.</summary>
    public long? Comment { get; init; }

    public DateTimeOffset Added { get; init; }

    public bool Open { get; init; } = true;

    public int Comments { get; init; }

    public DateTimeOffset? Updated { get; init; }

    /// <summary>What the user knows of it; null: nothing yet, so the first look is no news.</summary>
    public int? SeenComments { get; init; }

    public bool? SeenOpen { get; init; }

    [JsonIgnore]
    public bool HasNewComments => Followed && SeenComments is { } seen && Comments > seen;

    [JsonIgnore]
    public bool HasNewState => Followed && SeenOpen is { } seen && Open != seen;

    [JsonIgnore]
    public bool HasNews => HasNewComments || HasNewState;
}

/// <summary>
/// The issues of this user, in <c>diagnostics\my-reports.json</c>: only on
/// this PC, nobody is told what is in it. Used from any thread. A file that
/// cannot be read is put aside and never written over.
/// </summary>
public sealed class FollowStore
{
    /// <summary>The oldest that are neither the user's own nor followed any more go first.</summary>
    public const int MaxKept = 1000;

    private static readonly JsonSerializerOptions Options = new()
    {
        WriteIndented = true,
        PropertyNamingPolicy = JsonNamingPolicy.SnakeCaseLower,
        DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull,
    };

    private readonly string _file;
    private readonly TimeProvider _time;
    private readonly Lock _lock = new();
    private Dictionary<int, FollowedIssue>? _issues;
    private DateTimeOffset? _checked;
    private bool _readOnly;

    public FollowStore(string file, TimeProvider? time = null)
    {
        _file = file;
        _time = time ?? TimeProvider.System;
    }

    /// <summary>Raised after a change, on the thread that made it.</summary>
    public event EventHandler? Changed;

    /// <summary>The last change could not be saved: it holds until the program ends.</summary>
    public bool SaveFailed { get; private set; }

    private sealed record Saved(DateTimeOffset? Checked, IReadOnlyList<FollowedIssue> Issues);

    /// <summary>The newest first.</summary>
    public IReadOnlyList<FollowedIssue> All()
    {
        lock (_lock)
        {
            return Load().Values.OrderByDescending(i => i.Updated ?? i.Added).ThenByDescending(i => i.Number).ToList();
        }
    }

    public FollowedIssue? Get(int number)
    {
        lock (_lock)
        {
            return Load().GetValueOrDefault(number);
        }
    }

    /// <summary>Up to when the changes on GitHub were looked at (by its clock); null before the first time.</summary>
    public DateTimeOffset? Checked
    {
        get
        {
            lock (_lock)
            {
                Load();
                return _checked;
            }
        }
    }

    /// <summary>
    /// A report that was just sent: the user's own, and followed.
    /// <paramref name="comments"/> is how many the issue has with it, or null
    /// when the service did not say.
    /// </summary>
    public void AddSent(int number, string title, string? secret, long? comment, int? comments) => Change(number, i => i with
    {
        Title = i.Title.Length > 0 ? i.Title : title,
        Mine = true,
        Followed = true,
        // The first report on an issue keeps its proof: it may have opened it.
        Secret = i.Secret ?? secret,
        Comment = i.Secret is null ? comment : i.Comment,
        Comments = comments ?? i.Comments,
        SeenComments = comments ?? i.SeenComments,
        SeenOpen = true,
        Open = true,
    });

    /// <summary>Follows an issue as the user sees it now, or stops following it.</summary>
    public void SetFollowed(IssueRow row, bool followed) => Change(row.Number, i => With(i, row) with
    {
        Followed = followed,
        SeenComments = row.Comments,
        SeenOpen = row.Open,
    });

    /// <summary>The user says whether a report is theirs: one sent before the program remembered them.</summary>
    public void SetMine(IssueRow row, bool mine) => Change(row.Number, i => With(i, row) with
    {
        Mine = mine,
        Followed = mine || i.Followed,
        SeenComments = row.Comments,
        SeenOpen = row.Open,
    });

    /// <summary>The user has the issue before them as it is now.</summary>
    public void SetSeen(IssueRow row)
    {
        if (Get(row.Number) is not null)
        {
            Change(row.Number, i => With(i, row) with { SeenComments = row.Comments, SeenOpen = row.Open });
        }
    }

    /// <summary>
    /// What GitHub has now, up to <paramref name="until"/>; the numbers of the
    /// followed issues that have news since the last time.
    /// </summary>
    public IReadOnlyList<int> Observe(IEnumerable<IssueRow> rows, DateTimeOffset? until)
    {
        var news = new List<int>();
        bool changed;
        lock (_lock)
        {
            var issues = Load();
            changed = until is not null && until > (_checked ?? DateTimeOffset.MinValue);
            foreach (var row in rows)
            {
                if (!issues.TryGetValue(row.Number, out var i))
                {
                    continue;
                }

                var next = With(i, row) with
                {
                    // A comment that was deleted: the next one is new all the same.
                    SeenComments = i.SeenComments is { } seen ? Math.Min(seen, row.Comments) : row.Comments,
                    SeenOpen = i.SeenOpen ?? row.Open,
                };
                if (next != i)
                {
                    if (next.HasNews && (next.Comments > i.Comments || next.Open != i.Open))
                    {
                        news.Add(row.Number);
                    }

                    issues[row.Number] = next;
                    changed = true;
                }
            }

            if (changed)
            {
                _checked = until is null || until < _checked ? _checked : until;
                Save(issues);
            }
        }

        if (changed)
        {
            Changed?.Invoke(this, EventArgs.Empty);
        }

        return news;
    }

    private static FollowedIssue With(FollowedIssue i, IssueRow row) => i with
    {
        Title = row.Title.Length > 0 ? row.Title : i.Title,
        Open = row.Open,
        Comments = row.Comments,
        Updated = row.Updated ?? i.Updated,
    };

    private void Change(int number, Func<FollowedIssue, FollowedIssue> change)
    {
        lock (_lock)
        {
            var issues = Load();
            var next = change(issues.GetValueOrDefault(number) ?? new FollowedIssue(number) { Added = _time.GetUtcNow() });
            if (next.Mine || next.Followed)
            {
                issues[number] = next;
            }
            else
            {
                issues.Remove(number);
            }

            Save(issues);
        }

        Changed?.Invoke(this, EventArgs.Empty);
    }

    private Dictionary<int, FollowedIssue> Load()
    {
        if (_issues is not null)
        {
            return _issues;
        }

        _issues = [];
        try
        {
            var saved = JsonSerializer.Deserialize<Saved>(File.ReadAllBytes(_file), Options);
            foreach (var i in (saved?.Issues ?? []).Where(i => i is { Number: > 0 }))
            {
                _issues[i.Number] = i with { Title = i.Title ?? string.Empty };
            }

            _checked = saved?.Checked;
        }
        catch (Exception e) when (e is FileNotFoundException or DirectoryNotFoundException)
        {
        }
        catch (JsonException)
        {
            try
            {
                File.Move(_file, _file + ".damaged", overwrite: true);
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                _readOnly = true;
            }
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            // It may be whole: rather remember nothing new than lose it.
            _readOnly = true;
        }

        return _issues;
    }

    private void Save(Dictionary<int, FollowedIssue> issues)
    {
        foreach (var old in issues.Values.OrderBy(i => i.Followed).ThenBy(i => i.Mine).ThenBy(i => i.Added).Take(Math.Max(0, issues.Count - MaxKept)).ToList())
        {
            issues.Remove(old.Number);
        }

        try
        {
            if (_readOnly)
            {
                SaveFailed = true;
                return;
            }

            Directory.CreateDirectory(Path.GetDirectoryName(Path.GetFullPath(_file))!);
            var temp = _file + ".tmp";
            File.WriteAllBytes(temp, JsonSerializer.SerializeToUtf8Bytes(new Saved(_checked, issues.Values.OrderBy(i => i.Number).ToList()), Options));
            File.Move(temp, _file, overwrite: true);
            SaveFailed = false;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            SaveFailed = true;
        }
    }
}
