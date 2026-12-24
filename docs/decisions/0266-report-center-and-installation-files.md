# 0266 - A report center, replies, and installation files with a report

**Status:** proposed. The maintainer decided on 2026-12-24 what is listed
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
- **Stored files are sent once.** A file is skipped when its SHA-256 and that
  MD5 are both announced and it is less than 23 days old. The answer needs a
  ticket, so a filed report, and naming both hashes takes having the file.
- **A Durable Object counts** (`Ledger`): daily limits, room, tickets and
  request ids need exact, atomic answers, which the Cache API of the older
  limits cannot give. It stores no address, only a keyed hash that changes
  daily. The free plan includes it.
- No endpoint reads the files. The bucket's lifecycle rule deletes them, and
  a daily run of the worker does so again.
- The sending goes on when the page or the window is closed; the program
  ends after it.

## Design: reading
- **Through the worker, not GitHub directly.** Without a token GitHub allows
  60 requests an hour per address. Behind a content filter many users share
  one. The worker reads with its token and caches answers for all.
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
- What the user sent and follows is in `diagnostics\my-reports.json` on the
  PC only. Reports sent before this were not remembered: the user finds one
  by its number and marks it.

## Design: replies
- The worker's account posts them as "Andruna user". It accepts them only on
  open conversations of issues that are reports, breaks mentions, references
  and Markdown, and limits them per address, issue and day.
- A request id makes a repeated send one comment.
- **"The reporter" is proven.** The manager makes 256 random bits per report
  and sends their SHA-256 with it, which stands in a hidden line of the
  public issue. A reply shows the bits themselves. The hash reveals nothing
  and links no two reports.

## Rejected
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

## Open (the maintainer)
- May he receive copies of commercial apps? A legal question that this
  record does not answer. The bucket stays off until it is.
- R2 needs a payment method, also for the free 10 GB. The default limits stay
  within them.
- Whether the check for news is on by default (built so).
