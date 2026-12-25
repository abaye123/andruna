# 0266 - A report center, replies, and installation files with a report

**Status:** accepted, 2026-12-25. The maintainer decided on 2026-12-24 what is listed
first; the design below is for his review. The bucket is not turned on
before he has settled copyright and price ("Open").

## Context
A report sent from the manager ([ADR 0161](0161-reports-sent-from-the-app.md),
[ADR 0261](0261-one-report-flow-with-screenshots.md)) ends with a number.
Users have no GitHub account, so they do not see the answer and cannot give
one. Many problems happen in one app only, and the developer does not have
that app. While pictures were sent the page only said "sending".

## Decided by the maintainer
- A report may include the app's **installation files**, uploaded by the
  manager itself with real progress. They are private, kept in Cloudflare
  R2 for 30 days.
- The manager has a **report center**: the public issues, the user's own
  and the followed ones, a badge and a banner for news.
- **Replies** are sent from the program and are **always anonymous**.

## Design: installation files
- Off until ticked. Only `*.apk` of `app\<package>` are read, never the
  app's data. The files stay open from the checksum to the last byte, so
  what is sent is what was announced.
- **The report first.** It announces names, sizes and checksums, and gets an
  upload ticket (128 random bits, 24 hours). Parts of 5 MiB (R2's smallest)
  follow one by one. A lost connection is waited for as long as the user
  likes, and the upload goes on from the parts that arrived; a service that
  fails is asked 8 times. The issue mentions the files only once they are
  whole. A failure or a stop never loses the report, and the user is told
  which files arrived.
- **The worker cannot hash 500 MB** in the free plan's processor time. R2
  computes the MD5 of the part MD5s; the worker compares that with what was
  announced, and the developer's tool checks the SHA-256.
- **An upload touches only its own objects.** Hashes and sizes of public apps
  are public, so a key made of them could be overwritten by anybody. Each
  upload writes under its own random name; the ledger notes under the hashes
  where a file is only after R2 confirmed its size and MD5.
- **Stored files are sent once.** A file is skipped when its size, SHA-256 and
  that MD5 are all announced and it is less than 23 days old.
- **Deleted before free.** The room of a stopped upload is given back, and the
  user told that it is deleted, only after the bucket deleted it.
- A ticket takes 40 parts and 4 times those announced, as each costs.
- No endpoint reads the files. The bucket's lifecycle rule deletes them, and
  a daily run of the worker does so again.
- The sending goes on when the page or the window is closed; the program
  ends after it.

## Design: the ledger
- **A Durable Object counts and remembers** (`Ledger`): limits, room, tickets
  and what was posted need exact, atomic answers. The Cache API cannot give
  them: requests at the same moment all pass, and Cloudflare's documentation
  does not say that it works on a `workers.dev` address. All limits rest on
  the ledger, also the older ones of reports; when it fails nothing is filed.
  Only a deployment without it still counts in the cache.
- It stores no address, only a keyed hash that changes daily. The free plan
  includes it (100,000 requests and as many written rows a day).
- **A report is filed once.** GitHub's answer can be lost after it opened the
  issue. The app sends the same random number with each try; the ledger keeps
  it with the reporter's hash and the answer for 7 days. A repeated request
  gets that answer. After an unknown outcome the worker looks for the first
  one, and files nothing while GitHub does not say. The hash alone, which is
  public, gets no answer: that holds the upload tickets. A report changed
  after a try is another report.
- What GitHub refused is not counted; tries of replies have a limit of their
  own that counts them all.
- Cloudflare's invocation logs are off: they hold addresses and tickets.

## Design: reading
- **Through the worker, not GitHub directly.** Without a token GitHub allows
  60 requests an hour per address. Behind a content filter many users share
  one. The worker reads with its token and caches answers for all.
- **One object reads** (a second instance of the same class): requests for
  one page at the same moment wait for one answer. Reading gets at most 2,000
  of the token's 5,000 calls an hour, and stops while fewer than 1,500 are
  left, so reading cannot keep reports from being filed.
- **`/activity` is the same for everybody**: the program picks its own
  issues out of the 100 that changed last. The service is not told what the
  user follows; it does see which issue is opened.
- The check runs every 2 hours or so (1 minute after the start), only while
  the program runs, something is followed and the setting is on; with an
  `ETag`, and up to 16 hours apart after failures.
- Issues are strangers' text. A small parser gives text with a few
  attributes: no HTML, no direction-changing characters, a link shows its
  whole address (hosts in their ASCII form) before the browser opens it, and
  a picture is loaded only by a click.
- **What strangers write on GitHub is not shown** (added 2026-12-25). After
  the first release a stranger answered a report with a false "fix": a
  command to paste, which would have run a harmful program. People trust what
  they read inside the program. Only texts of developers (owner, member,
  collaborator) and those sent through the program are passed on. Of all
  others, contributors with merged pull requests too, the worker replaces
  title, text and name with fixed ones, which also protects the released
  version. The comment keeps its place, so counts, pages and "new" stay right.
  The manager does not show such a text either if a service sends it, and
  joins such comments into one line with their number.
- **Texts sent through the program are anybody's too.** Their links are broken
  when they are posted. Since the maintainer's account posts them, on GitHub
  advice in them would look like his. The worker refuses a reply that asks to
  run a command or to download a program. A report is not refused, since a
  real reporter would lose it: its description is replaced by a note, or only
  an address in it is left out. The rules are those of the check of comments
  on GitHub, tested with the same examples. They can be evaded, and crash and
  log text is not checked, so each issue also has a standing
  warning that developers never ask for that: from the worker for the released
  version, and from the manager in the user's language. Links work only in a
  developer's text.
- What the user sent and follows is in `diagnostics\my-reports.json` on the
  PC only. Reports sent before this were not remembered: the user finds one
  by its number and marks it.

## Design: replies
- The worker's account posts them as "Andruna user". It accepts them only on
  open conversations of issues that are reports, breaks mentions, references
  and Markdown, and limits them per address, issue and day. One address gets
  60 of the 500 a day.
- A request id makes a repeated send one comment. The program keeps the text
  and the id when the user leaves the page.
- Who wrote is known by the worker's account name. While GitHub does not give
  it, reading an issue and replying fail; nothing is guessed.
- **"The reporter" is proven.** The manager makes 256 random bits per report
  and sends their SHA-256 with it, which stands in a hidden line of the
  public issue. A reply shows the bits themselves. The hash reveals nothing
  and links no two reports.

## Rejected
- Only filtering strangers' texts by commands or addresses: a list of bad words is
  easily evaded, and what passes it looks approved.
- Replies that wait for the maintainer's approval.
- Leaving strangers' comments out of the answer: counts, pages and the marks
  of what is new would no longer agree with GitHub.
- GitHub sign-in in the manager: users have no account, and a token on the PC
  is one more secret.
- Asking for the followed numbers: it tells the service what each user
  follows, and cannot be cached.
- Pinning the worker's certificate: content filters replace it with one of
  a root the PC trusts.

## Consequences
- The manager now connects to the report service without a report being sent:
  when an app is chosen on the report page (does the service take files?), in
  the report center, and in the check above. The privacy page says so.
- An issue and its replies reach users about 2 minutes late.
- Anyone with the shipped key can fill the day's quota; then reports are
  filed without files.
- A useful answer of a stranger is seen only on GitHub, until a developer
  quotes it. It still counts as news of a followed report, since GitHub's list
  gives only the number of comments.

## Open (the maintainer)
- May he receive copies of commercial apps? A legal question that this
  record does not answer. The bucket stays off until it is.
- R2 needs a payment method, also for the free 10 GB. The default limits stay
  within them.
- Whether the check for news is on by default (built so).
