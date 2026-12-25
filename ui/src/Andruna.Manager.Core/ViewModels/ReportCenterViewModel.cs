using System.Collections.ObjectModel;
using System.Globalization;
using Andruna.Manager.Core.Diagnostics;
using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Mvvm;
using Andruna.Manager.Core.Reports;

namespace Andruna.Manager.Core.ViewModels;

/// <summary>Which issues the report center lists.</summary>
public enum IssueFilter
{
    All,
    Mine,
    Followed,
}

/// <summary>An issue in the list.</summary>
public sealed class IssueRowViewModel(IssueRow row, FollowedIssue? kept, IStrings strings)
{
    public IssueRow Row => row;

    public int Number => row.Number;

    /// <summary>A stranger's text: laid out in its own direction, without characters that steer it.</summary>
    public string Title { get; } = SafeMarkdown.Line(row.Title);

    public string MetaText { get; } = ReportTexts.Meta(row, strings);

    public bool IsMine => kept?.Mine == true;

    public bool IsFollowed => kept?.Followed == true;

    public bool HasNews => kept?.HasNews == true;

    public string MarksText { get; } = string.Join(", ", new[]
    {
        kept?.HasNews == true ? strings.Get("ReportCenterMarkNews") : null,
        kept?.Mine == true ? strings.Get("ReportCenterMarkMine") : null,
        kept?.Followed == true ? strings.Get("ReportCenterMarkFollowed") : null,
    }.OfType<string>());

    /// <summary>What a screen reader says.</summary>
    public override string ToString() => string.Join(", ", new[] { Title, MetaText, MarksText }.Where(t => t.Length > 0));
}

/// <summary>Texts the list, an issue and the notice share.</summary>
internal static class ReportTexts
{
    public static string State(bool open, IStrings strings) => strings.Get(open ? "ReportCenterOpen" : "ReportCenterClosed");

    public static string Date(DateTimeOffset at) => at.ToLocalTime().ToString("g", CultureInfo.CurrentCulture);

    public static string Meta(IssueRow row, IStrings strings) =>
        row.Updated is { } at
            ? strings.Format("ReportCenterMetaUpdated", row.Number, State(row.Open, strings), Comments(row.Comments, strings), Date(at))
            : strings.Format("ReportCenterMeta", row.Number, State(row.Open, strings), Comments(row.Comments, strings));

    private static string Comments(int count, IStrings strings) => count switch
    {
        0 => strings.Get("ReportCenterNoReplies"),
        1 => strings.Get("ReportCenterOneReply"),
        _ => strings.Format("ReportCenterReplies", count),
    };

    /// <summary>Why the service did not answer as asked, in a sentence.</summary>
    public static string Problem<T>(ServiceAnswer<T> answer, IStrings strings)
        where T : class => answer switch
        {
            { IsUnknownIssue: true } => strings.Get("ReportCenterUnknownIssue"),
            { IsUnsupported: true } => strings.Get("ReportCenterUnsupported"),
            { Failure: SendFailure.Network or SendFailure.Timeout } => strings.Get("ReportCenterOffline"),
            { Failure: SendFailure.Blocked } => strings.Get("ReportCenterBlocked"),
            { Failure: SendFailure.TooMany, RetryAfter: { } wait } => strings.Format("ReportCenterTooManyMinutes", (int)Math.Ceiling(Math.Max(1, wait.TotalMinutes))),
            { Failure: SendFailure.TooMany } => strings.Get("ReportCenterTooMany"),
            _ => strings.Get("ReportCenterServer"),
        };
}

/// <summary>
/// The report center's list (ADR 0266): the public issues of the project,
/// read through the report service, and what this PC knows of the user's own.
/// Used on the user interface's thread.
/// </summary>
public sealed class ReportCenterViewModel(ReportService? service, FollowStore store, IStrings strings) : ObservableObject
{
    public const int MaxSearch = 100;

    private IssueFilter _filter;
    private bool? _open = true;
    private string _search = string.Empty;
    private bool _loading;
    private bool _more;
    private string _problem = string.Empty;
    private int _page;
    private int _run;

    public ObservableCollection<IssueRowViewModel> Rows { get; } = [];

    public IssueFilter Filter => _filter;

    public bool? Open => _open;

    public string Search => _search;

    public bool IsLoading
    {
        get => _loading;
        private set
        {
            if (SetProperty(ref _loading, value))
            {
                OnPropertyChanged(nameof(EmptyText));
                OnPropertyChanged(nameof(CanLoadMore));
            }
        }
    }

    public bool CanLoadMore => _more && !_loading;

    /// <summary>Why the list could not be read, or is not the newest; empty when it is.</summary>
    public string ProblemText
    {
        get => _problem;
        private set
        {
            if (SetProperty(ref _problem, value))
            {
                OnPropertyChanged(nameof(EmptyText));
            }
        }
    }

    /// <summary>Said in place of an empty list.</summary>
    public string EmptyText => Rows.Count > 0 || _loading || _problem.Length > 0 ? string.Empty
        : _search.Length > 0 ? strings.Get("ReportCenterNothingFound")
        : _filter switch
        {
            IssueFilter.Mine => strings.Get("ReportCenterNoneMine"),
            IssueFilter.Followed => strings.Get("ReportCenterNoneFollowed"),
            _ => strings.Get("ReportCenterNone"),
        };

    /// <summary>Lists anew what is asked for now; an answer to an earlier question is dropped.</summary>
    /// <param name="open">Open or closed ones; null: both.</param>
    public async Task ShowAsync(IssueFilter filter, bool? open, string search)
    {
        search = search.Trim();
        (_filter, _open, _search) = (filter, open, search.Length > MaxSearch ? search[..MaxSearch] : search);
        var run = ++_run;
        _more = false;
        _page = 0;
        ProblemText = string.Empty;
        if (filter != IssueFilter.All)
        {
            IsLoading = false;
            ShowKept();
            return;
        }

        Rows.Clear();
        IsLoading = true;
        await LoadAsync(run);
    }

    public Task MoreAsync() => CanLoadMore ? LoadAsync(_run) : Task.CompletedTask;

    public Task RefreshAsync() => ShowAsync(_filter, _open, _search);

    /// <summary>What is kept on this PC changed: the marks of the rows, and the lists that come from it.</summary>
    public void KeptChanged()
    {
        if (_filter != IssueFilter.All)
        {
            ShowKept();
            return;
        }

        var kept = store.All().ToDictionary(i => i.Number);
        for (var i = 0; i < Rows.Count; i++)
        {
            var next = new IssueRowViewModel(Rows[i].Row, kept.GetValueOrDefault(Rows[i].Number), strings);
            if (next.MarksText != Rows[i].MarksText)
            {
                Rows[i] = next;
            }
        }
    }

    /// <summary>The number a search asks for: "123" or "#123".</summary>
    private static int? NumberIn(string search) =>
        int.TryParse(search.StartsWith('#') ? search[1..] : search, NumberStyles.None, CultureInfo.InvariantCulture, out var n) && n > 0 ? n : null;

    private async Task LoadAsync(int run)
    {
        if (service is null)
        {
            IsLoading = false;
            ProblemText = strings.Get("ReportCenterUnsupported");
            return;
        }

        IsLoading = true;
        IReadOnlyList<IssueRow> found = [];
        var (more, problem) = (false, string.Empty);
        if (NumberIn(_search) is { } number)
        {
            var answer = await service.IssueAsync(number);
            if (answer.Value is { } issue)
            {
                found = [issue.Row];
            }
            else if (!answer.IsUnknownIssue)
            {
                problem = ReportTexts.Problem(answer, strings);
            }
        }
        else
        {
            var answer = await service.IssuesAsync(_open, _search, _page + 1);
            if (answer.Value is { } page)
            {
                (found, more) = (page.Issues, page.More);
            }
            else
            {
                // The rest can be asked for again.
                (more, problem) = (_page > 0, ReportTexts.Problem(answer, strings));
            }
        }

        if (run != _run)
        {
            return;
        }

        if (problem.Length == 0)
        {
            _page++;
            store.Observe(found, null);
        }

        var kept = store.All().ToDictionary(i => i.Number);
        // The list moved on between two pages: an issue may come again.
        foreach (var row in found.Where(r => Rows.All(o => o.Number != r.Number)))
        {
            Rows.Add(new IssueRowViewModel(row, kept.GetValueOrDefault(row.Number), strings));
        }

        _more = more;
        ProblemText = problem;
        IsLoading = false;
        OnPropertyChanged(nameof(CanLoadMore));
        OnPropertyChanged(nameof(EmptyText));
    }

    private void ShowKept()
    {
        Rows.Clear();
        var number = NumberIn(_search);
        foreach (var i in store.All()
                     .Where(i => _filter == IssueFilter.Mine ? i.Mine : i.Followed)
                     .Where(i => _open is null || i.Open == _open)
                     .Where(i => _search.Length == 0 || i.Number == number || i.Title.Contains(_search, StringComparison.CurrentCultureIgnoreCase))
                     .OrderByDescending(i => i.HasNews))
        {
            Rows.Add(new IssueRowViewModel(new IssueRow(i.Number, i.Title, i.Open, i.Comments, i.Updated), i, strings));
        }

        OnPropertyChanged(nameof(CanLoadMore));
        OnPropertyChanged(nameof(EmptyText));
    }
}

/// <summary>
/// The issue's own text or one comment. What strangers wrote on GitHub is
/// never shown (ADR 0266), whatever the service gives: only that they wrote.
/// Links work only in a developer's text.
/// </summary>
public sealed class IssuePostViewModel
{
    /// <summary>Stands for <paramref name="count"/> comments in a row that strangers wrote on GitHub; 0: for the issue's own text.</summary>
    public IssuePostViewModel(int count, bool isNew, IStrings strings)
    {
        HiddenComments = count;
        HeaderText = count switch
        {
            0 => strings.Get("ReportCenterHiddenIssue"),
            1 => strings.Get("ReportCenterHiddenComment"),
            _ => strings.Format("ReportCenterHiddenComments", count),
        };
        IsNew = isNew;
        Blocks = [];
    }

    public IssuePostViewModel(IssueAuthor author, string? name, bool reporter, DateTimeOffset? created, string body, bool isNew, IStrings strings)
    {
        var who = author switch
        {
            IssueAuthor.User => strings.Get(reporter ? "ReportCenterAuthorReporter" : "ReportCenterAuthorUser"),
            IssueAuthor.Developer => strings.Format("ReportCenterAuthorDeveloper", SafeMarkdown.Line(name, 60)),
            _ => throw new ArgumentOutOfRangeException(nameof(author), author, "A stranger's text is not shown."),
        };
        HeaderText = created is { } at ? strings.Format("ReportCenterPostHeader", who, ReportTexts.Date(at)) : who;
        IsDeveloper = author == IssueAuthor.Developer;
        IsNew = isNew;
        var blocks = SafeMarkdown.Parse(body);
        Blocks = IsDeveloper ? blocks : SafeMarkdown.WithoutLinks(blocks);
    }

    /// <summary>How many comments this stands for, when their text is not shown.</summary>
    public int HiddenComments { get; }

    public string HeaderText { get; }

    public bool IsDeveloper { get; }

    /// <summary>It came since the user last looked.</summary>
    public bool IsNew { get; }

    public IReadOnlyList<MdBlock> Blocks { get; }
}

/// <summary>
/// The issues with a reply begun or on its way: they outlive their page, so
/// leaving it loses neither the text nor the number under which a reply that
/// may have arrived is tried again.
/// </summary>
public sealed class IssueDrafts(ReportService? service, FollowStore store, IStrings strings)
{
    private readonly Dictionary<int, IssueViewModel> _kept = [];

    /// <summary>The issue as the user left it, or anew. On the user interface's thread.</summary>
    public IssueViewModel Get(int number)
    {
        foreach (var done in _kept.Values.Where(i => !i.HasDraft).ToList())
        {
            _kept.Remove(done.Number);
        }

        if (_kept.TryGetValue(number, out var issue))
        {
            issue.Reopen();
        }
        else
        {
            _kept[number] = issue = new IssueViewModel(number, service, store, strings);
        }

        return issue;
    }
}

/// <summary>One issue with its comments, and the user's reply to it.</summary>
public sealed class IssueViewModel(int number, ReportService? service, FollowStore store, IStrings strings) : ObservableObject
{
    /// <summary>The service's limit of a reply.</summary>
    public const int MaxReply = 2000;

    private readonly HashSet<long> _shown = [];
    private IssueText? _issue;
    private bool _loading;
    private bool _sending;
    private bool _more;
    private bool _repliesOffered;
    private string _problem = string.Empty;
    private string _reply = string.Empty;
    private string _replyProblem = string.Empty;
    private bool _replied;
    private int _page;

    /// <summary>Comments read so far, also those not shown.</summary>
    private int _comments;
    private int _seenBefore = int.MaxValue;
    private (string Id, string Text)? _request;

    public int Number => number;

    public string NumberText => strings.Format("ReportCenterNumber", number);

    public string Title => SafeMarkdown.Line(_issue?.Row.Title ?? store.Get(number)?.Title);

    public string MetaText => _issue is { } i ? ReportTexts.Meta(i.Row, strings) : string.Empty;

    public bool IsLoaded => _issue is not null;

    /// <summary>The issue on GitHub, opened in the browser by a click.</summary>
    public Uri? Url => _issue?.Url;

    /// <summary>The issue's text, then its comments, the oldest first.</summary>
    public ObservableCollection<IssuePostViewModel> Posts { get; } = [];

    public bool IsLoading
    {
        get => _loading;
        private set
        {
            if (SetProperty(ref _loading, value))
            {
                OnPropertyChanged(nameof(CanLoadMore));
            }
        }
    }

    public bool CanLoadMore => _more && !_loading;

    public string ProblemText
    {
        get => _problem;
        private set => SetProperty(ref _problem, value);
    }

    public bool IsFollowed => store.Get(number)?.Followed == true;

    public bool IsMine => store.Get(number)?.Mine == true;

    /// <summary>It was sent from the program, before the program remembered that: the user may say so.</summary>
    public bool CanClaim => _issue is { Row.FromApp: true } && store.Get(number) is not { Mine: true, Secret: not null };

    public bool ShowsReply => _issue is { CanReply: true, Locked: false } && _repliesOffered;

    /// <summary>Why there is no place for a reply; empty while loading and when there is one.</summary>
    public string NoReplyText => _issue is null || ShowsReply ? string.Empty
        : _issue.Locked ? strings.Get("ReportCenterLocked")
        : !_repliesOffered ? strings.Get("ReportCenterNoRepliesYet")
        : strings.Get("ReportCenterNotAReport");

    /// <summary>That the reply is public and without a name, and whether it will be marked as the reporter's.</summary>
    public string PublicText => strings.Get(store.Get(number)?.Secret is null ? "ReportCenterReplyPublic" : "ReportCenterReplyPublicReporter");

    public string Reply
    {
        get => _reply;
        set
        {
            if (SetProperty(ref _reply, value))
            {
                _replied = false;
                OnPropertyChanged(nameof(CanSend));
                OnPropertyChanged(nameof(HasReplied));
            }
        }
    }

    public bool CanSend => ShowsReply && !_sending && _reply.Trim().Length is > 0 and <= MaxReply;

    public bool IsSending
    {
        get => _sending;
        private set
        {
            if (SetProperty(ref _sending, value))
            {
                OnPropertyChanged(nameof(CanSend));
            }
        }
    }

    public string ReplyProblemText
    {
        get => _replyProblem;
        private set => SetProperty(ref _replyProblem, value);
    }

    public bool HasReplied => _replied;

    /// <summary>There is a reply here that is not posted.</summary>
    public bool HasDraft => _sending || !string.IsNullOrWhiteSpace(_reply);

    /// <summary>Another page shows it: what the user saw on the last one is not new any more.</summary>
    internal void Reopen() => _seenBefore = int.MaxValue;

    public async Task LoadAsync()
    {
        if (service is null)
        {
            ProblemText = strings.Get("ReportCenterUnsupported");
            return;
        }

        if (_loading)
        {
            return;
        }

        IsLoading = true;
        ProblemText = string.Empty;
        try
        {
            var offer = service.OfferAsync();
            var answer = await service.IssueAsync(number);
            if (answer.Value is not { } issue)
            {
                ProblemText = ReportTexts.Problem(answer, strings);
                return;
            }

            _repliesOffered = (await offer).Value?.Replies == true;
            _issue = issue;
            var kept = store.Get(number);
            _seenBefore = Math.Min(_seenBefore, kept is { HasNewComments: true, SeenComments: { } seen } ? seen : int.MaxValue);
            Posts.Clear();
            _shown.Clear();
            Posts.Add(issue.Author == IssueAuthor.Other
                ? new IssuePostViewModel(0, false, strings)
                : new IssuePostViewModel(issue.Author, issue.Name, issue.Row.FromApp, issue.Row.Created, issue.Body, false, strings));
            (_page, _comments) = (0, 0);
            _more = false;
            OnPropertyChanged(string.Empty);
            var all = await LoadCommentsAsync();
            // What could not be shown is not read.
            if (all)
            {
                store.SetSeen(issue.Row);
            }
        }
        finally
        {
            IsLoading = false;
            OnPropertyChanged(string.Empty);
        }
    }

    public async Task MoreAsync()
    {
        if (!CanLoadMore)
        {
            return;
        }

        IsLoading = true;
        ProblemText = string.Empty;
        try
        {
            await LoadCommentsAsync();
        }
        finally
        {
            IsLoading = false;
        }
    }

    /// <summary>One more page of comments; false when it did not come.</summary>
    private async Task<bool> LoadCommentsAsync()
    {
        var answer = await service!.CommentsAsync(number, _page + 1);
        if (answer.Value is not { } page)
        {
            _more = true;
            ProblemText = ReportTexts.Problem(answer, strings);
            return false;
        }

        _page++;
        _more = page.More;
        foreach (var c in page.Comments)
        {
            if (_shown.Add(c.Id))
            {
                AddPost(c, ++_comments > _seenBefore);
            }
        }

        return true;
    }

    /// <summary>Adds a comment; strangers' comments in a row are one line.</summary>
    private void AddPost(IssueComment c, bool isNew)
    {
        if (c.Author != IssueAuthor.Other)
        {
            Posts.Add(new IssuePostViewModel(c.Author, c.Name, c.Reporter, c.Created, c.Body, isNew, strings));
        }
        else if (Posts[^1] is { HiddenComments: > 0 } before)
        {
            Posts[^1] = new IssuePostViewModel(before.HiddenComments + 1, before.IsNew || isNew, strings);
        }
        else
        {
            Posts.Add(new IssuePostViewModel(1, isNew, strings));
        }
    }

    public void SetFollowed(bool followed)
    {
        if (_issue is { } issue && followed != IsFollowed)
        {
            store.SetFollowed(issue.Row, followed);
            OnPropertyChanged(string.Empty);
        }
    }

    /// <summary>"This is my report": only a mark on this PC; it proves nothing to the service.</summary>
    public void SetMine(bool mine)
    {
        if (_issue is { } issue && mine != IsMine)
        {
            store.SetMine(issue.Row, mine);
            OnPropertyChanged(string.Empty);
        }
    }

    /// <summary>
    /// Posts the reply. After a failure the same text is sent under the same
    /// number, so one that did arrive is not posted twice. The user follows
    /// the issue from then on.
    /// </summary>
    public async Task SendReplyAsync()
    {
        if (!CanSend || _issue is not { } issue)
        {
            return;
        }

        var text = _reply.Trim();
        if (_request?.Text != text)
        {
            _request = (Guid.NewGuid().ToString("N"), text);
        }

        IsSending = true;
        ReplyProblemText = string.Empty;
        try
        {
            var kept = store.Get(number);
            var answer = await service!.ReplyAsync(number, _request.Value.Id, text, kept?.Secret, kept?.Secret is null ? null : kept.Comment);
            if (answer.Value is not { } comment)
            {
                ReplyProblemText = answer switch
                {
                    { Error: "locked" } => strings.Get("ReportCenterLocked"),
                    { Error: "not_a_report" } => strings.Get("ReportCenterNotAReport"),
                    { Error: "text_not_allowed" } => strings.Get("ReportCenterReplyNotAllowed"),
                    { Error: "in_progress" } or { Failure: SendFailure.Timeout or SendFailure.Network } => strings.Get("ReportCenterReplyUnknown"),
                    _ => ReportTexts.Problem(answer, strings),
                };
                return;
            }

            _request = null;
            // Loaded again meanwhile.
            issue = _issue;
            if (_shown.Add(comment.Id))
            {
                _comments++;
                AddPost(comment, false);
                _issue = issue with { Row = issue.Row with { Comments = issue.Row.Comments + 1, Updated = comment.Created ?? issue.Row.Updated } };
            }

            // Follows the issue, and the user's own words are no news.
            store.SetFollowed(_issue.Row, true);
            Reply = string.Empty;
            _replied = true;
            OnPropertyChanged(string.Empty);
        }
        finally
        {
            IsSending = false;
        }
    }
}

/// <summary>
/// The number beside "Report center" in the menu, and the message above the
/// page when a followed issue changed. One for the whole run of the program.
/// </summary>
public sealed class ReportNewsViewModel : ObservableObject
{
    private readonly FollowStore _store;
    private readonly IStrings _strings;
    private IReadOnlyList<FollowedIssue> _news;
    private bool _dismissed;

    /// <param name="post">Runs an action on the user interface's thread.</param>
    public ReportNewsViewModel(FollowStore store, FollowWatcher? watcher, IStrings strings, Action<Action> post)
    {
        (_store, _strings) = (store, strings);
        _news = News();
        store.Changed += (_, _) => post(Update);
        if (watcher is not null)
        {
            watcher.News += (_, _) => post(() =>
            {
                _dismissed = false;
                Update();
            });
        }
    }

    public int Count => _news.Count;

    public bool HasNews => Count > 0;

    public bool ShowsNotice => HasNews && !_dismissed;

    /// <summary>The issue the message's button opens; null when there are several: then the list.</summary>
    public int? Target => _news is [var one] ? one.Number : null;

    public string NoticeTitle => _news switch
    {
        [] => string.Empty,
        [{ HasNewComments: true } one] => _strings.Format("ReportNewsReply", one.Number),
        [{ Open: false } one] => _strings.Format("ReportNewsClosed", one.Number),
        [var one] => _strings.Format("ReportNewsReopened", one.Number),
        _ => _strings.Format("ReportNewsSeveral", Count),
    };

    public string NoticeText => _news is [var one] ? one.Title : string.Empty;

    /// <summary>The user closed the message; the number stays until the issues are opened.</summary>
    public void Dismiss()
    {
        _dismissed = true;
        OnPropertyChanged(nameof(ShowsNotice));
    }

    private void Update()
    {
        _news = News();
        OnPropertyChanged(string.Empty);
    }

    private List<FollowedIssue> News() => _store.All().Where(i => i.HasNews).Select(i => i with { Title = SafeMarkdown.Line(i.Title) }).ToList();
}
