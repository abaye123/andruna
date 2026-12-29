# report-worker

The Cloudflare Worker that turns a report sent from the Andruna app into
an issue on the public repository `abaye123/andruna`, so that users need
no GitHub account ([ADR 0161](../../docs/decisions/0161-reports-sent-from-the-app.md)).
Plain JavaScript (an ES module), no framework, no dependencies.

| Path | Contents |
| --- | --- |
| `src/worker.js` | The request handler: key check, body size cap, rate limits, GitHub calls |
| `src/report.js` | Pure functions: validation, sanitizing, the deduplication marker, the issue text |
| `src/installer.js` | Pure functions of the installer report (ADR 0174): validation, marker, counters, issue text |
| `src/pictures.js` | Pure functions of a report's pictures (ADR 0261): what a picture may be, its name, the issue text |
| `src/files.js`, `src/upload.js` | The installation files of a report (ADR 0266): pure functions, and the upload with a ticket |
| `src/reader.js`, `src/replies.js`, `src/shape.js`, `src/center.js` | The report center (ADR 0266): pure functions of reading issues and of replies, and their endpoints |
| `src/advice.js` | Finds text that asks to run a command or to download a program; the rules of `.github/comment-guard/guard.py` |
| `src/notes.js` | The texts of the worker's own that users read in the report center, in English and Hebrew |
| `src/reads.js` | Reading GitHub for the report center, once for everybody, inside a Durable Object |
| `src/ledger.js` | The Durable Object that counts, and remembers uploads and what was posted |
| `src/http.js` | What the endpoints share: answers, the GitHub client, the limits |
| `tools/fetch-files.mjs` | For the developer: fetches the installation files of a report |
| `test/files.test.js`, `test/center.test.js` | Tests of both against the fakes in `testing/fakes.js` (GitHub, cache, R2, Durable Object) |
| `test/report.test.js` | Unit tests of `src/report.js` |
| `test/installer.test.js` | Unit tests of `src/installer.js`, and of the `/installer` handler against a fake GitHub, cache and KV |
| `test/pictures.test.js` | Unit tests of `src/pictures.js`, and of uploading and serving pictures against a fake GitHub, cache and KV |
| `wrangler.toml` | Example configuration, without secrets |

## Endpoints

`POST /report` (a crash or a problem) and `POST /feedback` (a suggestion),
with the header `X-Report-Key` and a JSON body:

| Field | Values |
| --- | --- |
| `kind` | `crash` or `problem` on `/report`; `suggestion` on `/feedback` |
| `reason` | crash: `exception`, `native_crash`, `exit_code`; problem and suggestion: `app` (then `package` is required) or `andruna` |
| `package` | An Android package name, required for crashes |
| `andruna_version`, `windows_version`, `architecture`, `language` | The environment (`architecture`: `X64`, `Arm64`, `X86`, `Arm`; `language`: `en`, `he`) |
| `description` | Up to 2,000 characters; at least 10 for problems and suggestions |
| `crash` | The crash (exit code, exception); required for crashes, at most 4,000 characters kept |
| `log` | The redacted log; the newest 50,000 characters are kept. Ignored for suggestions |
| `pictures` | Optional: how many pictures (0 to 4) the app will upload after this |
| `installation_files` | Optional, with a `package`: the files the app will upload after this, see [Installation files](#installation-files) |
| `reporter` | Optional: the SHA-256 (64 hex digits) of a random secret the app keeps, see [Replies](#replies) |
| `request_id` | Optional, with `reporter`: 32 random hex digits, the same for each try of one report |

The answer is always JSON: `{ "ok", "issue", "url", "duplicate", "error" }`.

| Status | `error` | When |
| --- | --- | --- |
| 201 | | A new issue was opened |
| 200 | | An open issue had the same crash; a comment was added (`duplicate: true`) |
| 400 | `bad_json`, `invalid_<field>`, `description_too_short`, `description_too_long` | The request is malformed |
| 401 | `unauthorized` | Wrong or missing `X-Report-Key` |
| 404, 405 | `not_found`, `method_not_allowed` | Another path or method |
| 409 | `in_progress` | An earlier try of the same report is on its way; ask again |
| 409 | `already_sent` | A report with this `reporter` was sent under another `request_id`, or none |
| 413 | `too_large` | The body is over 384 KiB (the longest report with every letter written as `\uXXXX`, as the first app versions send Hebrew) |
| 429 | `too_many` | A rate limit was reached |
| 502 | `github_error` | GitHub refused the request (see the worker's logs) |
| 503 | `not_configured` | A secret is missing |

**Trying again.** With `reporter` and `request_id` a report is filed once,
however often it is sent: the ledger keeps its answer for 7 days and gives it
again (200). When GitHub's answer was lost, the next try first looks for the
issue or comment, and answers 502 without filing while GitHub does not say.
Without the two fields, or without the ledger, each request is a report.

**Advice to run or download something is not posted** (`src/advice.js`). The
worker writes as the maintainer's account, so on GitHub it would look like
his. A report is never refused for it, because its crash and log would be lost
too: an address of a program, a file host or a link shortener becomes
`(address removed)`, and a description that asks to run a command is replaced
by a fixed note, also in the title. The note tells the reporter to
describe the problem in a reply. A reply is refused (below). Crash and log text is
not checked, since logs contain commands; it stands in code blocks. The rules
are tested with `.github/comment-guard/examples.json`, as the Python ones are.

## Pictures

([ADR 0261](../../docs/decisions/0261-one-report-flow-with-screenshots.md))
A report is filed first and its pictures follow, so a picture that cannot
be stored never loses the report.

1. The report says how many pictures come (`pictures`). The answer then
   also has `"pictures": { "upload": "<ticket>", "error": null }`, or
   `upload: null` with `not_configured` (no KV namespace) or
   `storage_failed`. An answer without `pictures` comes from a worker older
   than this. A report without the field gets the answer it always got.
2. `POST /pictures?ticket=<ticket>` within 10 minutes, with `X-Report-Key`,
   as `multipart/form-data`: exactly the announced number of files, all
   named `picture`. The worker stores them and adds a "Pictures" part to
   the issue, or to the comment when the crash was already reported.
   Repeating the request changes nothing.

| Status | `error` | When |
| --- | --- | --- |
| 200 | | The pictures are in the issue |
| 400 | `invalid_ticket`, `bad_form`, `invalid_pictures` | Malformed, or another number of files than announced |
| 400 | `invalid_picture`, `invalid_picture_size`, `picture_too_large` | A file is no plain PNG or JPEG, is over 4,096 pixels a side, or over 1 MiB |
| 404 | `unknown_ticket` | The ticket is unknown or expired |
| 413 | `too_large` | The upload is over 4 MiB and 16 KiB |
| 429 | `too_many` | More than 10 uploads an hour from the address |
| 502, 503 | `github_error`; `not_configured`, `storage_failed` | GitHub or KV failed; nothing stays stored |

A file must be one whole PNG or JPEG from its signature to its end, with
no text, EXIF, XMP, ICC, animation or trailing data.
`GET /picture/<32 hex digits>.png` (or `.jpg`) serves it without a key, as
an image only (fixed `Content-Type`, `nosniff`, a CSP that allows nothing).
The name is 128 random bits, but the issue shows it, so a picture is public.
KV deletes pictures after 180 days (`PICTURE_SECONDS` in `src/worker.js`).

**Deleting a picture.** Its address in the issue ends with
`/picture/<id>.png`:

```sh
wrangler kv key delete "picture:<id>" --binding REPORT_PICTURES --remote
```

Also take the image out of the issue. The worker lets caches keep a picture
for an hour, KV can take a minute to forget it everywhere, and GitHub shows
images through its own cache: open the issue, copy the image's
`camo.githubusercontent.com` address, and `curl -X PURGE <that address>`.

**Limits.** On Cloudflare's free plan KV holds 1 GB and takes 1,000 writes a
day per account (`INSTALLER_ISSUES` included); a report with 4 pictures
takes 5 writes and at most 4 MiB. When they run out, reports are still filed
without pictures.

## Installation files

([ADR 0266](../../docs/decisions/0266-report-center-and-installation-files.md))
The app's APK files, for the developer alone. As with pictures the report
is filed first. All requests need `X-Report-Key`, and all but `/service`
the ticket.

1. `GET /service` answers `{ "ok", "files", "issues": true, "replies" }`.
   `files` is `{ "max_bytes", "max_files", "part_bytes", "days" }`, or
   `null` while `REPORT_FILES` or `LEDGER` is not bound; the app then does
   not offer the files.
2. The report's `installation_files` is a list of up to 60 of
   `{ "name", "size", "sha256", "md5" }`: `md5` is the MD5 of the MD5s
   (16 bytes each) of the file's 5 MiB parts, as R2 computes it. The answer then has
   `"files": { "upload": "<ticket>", "error": null, "seconds": 86400 }`, or
   `upload: null` with `not_configured`, `too_large` (over 500 MiB in all),
   `too_many` (a daily limit), `storage_full` or `storage_failed`; the
   report is filed in each case. A malformed list is refused with 400
   `invalid_installation_files` before anything is filed.
3. `GET /files?ticket=<ticket>`: for every file, `stored` (nothing to send)
   and the `parts` that are here. An upload that was cut goes on from this.
4. `PUT /files/<file>/<part>?ticket=<ticket>`: the bytes of one part (files
   count from 0, parts from 1), with its exact `Content-Length`.
   Sending a part again is harmless; after 40 parts and 4 times the
   announced number the ticket takes no more (409 `too_many_parts`).
5. `POST /files/finish?ticket=<ticket>` puts the parts together, writes the
   developer's list and adds "Installation files" to the issue or comment:
   names, sizes and SHA-256, no address. 409 `incomplete` with the state of
   each file while something is missing, or what arrived is not the
   announced file, which then has to be sent again; with `&partial=1` the rest is
   given up. 409 `in_progress` while another finish runs. Repeating it gives
   the same answer.
6. `DELETE /files?ticket=<ticket>` gives up. `cancelled: true`: everything
   sent is deleted; `false`: the upload is over, unknown, or being finished;
   503 `storage_failed`: not deleted yet, the daily run tries again.

A ticket works for 24 hours and for one report, and is over when the upload
is finished. Without it nothing can be asked, also not whether a file is
stored: a stored file is only skipped when a new report names its size, its
SHA-256 and its MD5.

**What is stored.** `files/<random name of the upload>/<file>` for each file,
so that no upload can touch what another one stored,
and `issue/<number>/report.json` or `issue/<number>/comment-<id>.json` with
the list. No endpoint reads them. They are deleted after 30 days by the
bucket's lifecycle rule and, should that be missing, by the worker's daily
run. A stored file is used again only in its first 23 days.

**Limits.** Per address and day, in all per day, and stored in all:
`FILES_DAY_ADDRESS_MB`, `FILES_DAY_TOTAL_MB` and `FILES_STORED_MB` in
`wrangler.toml`. They are counted by the ledger, exactly and not per data
center. It keeps no address, only a keyed hash that changes every day.

**Fetching the files (the developer).**

```sh
wrangler login
node tools/fetch-files.mjs <issue>                # the report itself
node tools/fetch-files.mjs <issue> <comment id>   # a repeated crash: #issuecomment-<id>
```

It saves them in `report-<issue>` and checks size and SHA-256. By hand:
`wrangler r2 object get andruna-report-files/issue/<number>/report.json --file files.json --remote`,
then the same for every `key` in it. Always check the SHA-256: the worker
only has the sender's word for it. The files come from strangers; install
them only where a harmful app does no damage. To delete a file earlier:
`wrangler r2 object delete andruna-report-files/<key> --remote`.

## Reading the issues

For the app's report center. GitHub allows 60 requests an hour to an
address without a token, too few where many users share the address of a
content filter, so the worker reads with its token and keeps the answers in
one Durable Object, and in the Cache API in front of it, for all. Requests for
the same page at the same moment wait for one answer. Answers have an `ETag`;
`If-None-Match` gives 304.

| Endpoint | Answer | Kept |
| --- | --- | --- |
| `GET /issues?state=open\|closed\|all&q=<words>&page=<n>` | `issues` (20 a page, the last changed first), `total`, `more` | 2 minutes |
| `GET /issues/<n>` | `issue`, with its Markdown text | 1 minute |
| `GET /issues/<n>/comments?page=<n>` | `comments` (30 a page), `more` | 1 minute |
| `GET /activity?page=<1 to 5>` | The 100 issues that changed last: number, title, state, number of comments; `oldest`, `more` | 5 minutes |

`/activity` is the same for everybody: the app looks for the issues it
follows by itself, so the worker does not learn which these are. Pull
requests and the automatic lists of ADR 0174 are left out. `author` is
`user` (through the app), `developer` (GitHub calls them owner, member or
collaborator) or `other`; that a text came through the app is believed only
of the worker's own account.

**Strangers' texts are not passed on.** People trust what they read inside the
app, and anyone can comment on GitHub, for example a "fix" that is a command
to paste. Of `other` (also contributors with merged pull requests) the title,
the text and the name are replaced by fixed ones (`src/notes.js`). The comment
stays in its place, so `comments`, pages and the app's marks of what is new
agree with GitHub. Nothing is filtered by content: such a list is easily
evaded. To show a stranger's useful comment, a developer quotes it.

Texts sent through the app are shown, and anyone can send one. Their links and
Markdown are broken when they are posted, but a command in one is still text
that can be copied. So every issue's `body` starts with a warning, ended
by the line `<!-- andruna-text -->`; an app with a warning of its own leaves
out what stands before that line.

Errors: 400 `invalid_query`, 404 `unknown_issue`, 429 `too_many` with
`Retry-After`, 502 `github_error`, 503 `not_configured` without the ledger.
Only what has to be asked of GitHub is limited: 600 an hour per network, 2,000
an hour, 600 a minute and 20 searches a minute in all. The token's other 3,000
an hour are for reports; when GitHub says that fewer than 1,500 are left,
reading waits for the next hour.

## Replies

`POST /issues/<n>/replies` with
`{ "request_id", "text", "secret", "comment" }`: posts a comment as "Andruna
user", always without a name. The text (1 to 2,000 characters) is quoted and
made inert like a report's description.

- `request_id` (32 hex digits) makes it safe to repeat: the ledger remembers
  it for 7 days, and when GitHub's answer was lost the worker looks for the
  comment before it posts. 409 `in_progress` while the first try runs.
- `secret` (64 hex digits, optional) proves that the user sent the report.
  The report carried only its SHA-256, which stands in a hidden line of the
  issue; the secret itself is never stored. For a repeated crash the hash is
  in the added comment, whose id (`follow.comment` in the report's answer)
  goes into `comment`. Without proof the reply is posted without the mark.
- Refused: 403 `not_a_report` (not labeled `from-app`, a pull request, or an
  automatic list) and `locked`; 400 `invalid_<field>`, `text_empty`,
  `text_too_long`, `text_not_allowed` (it asks to run a command or to
  download a program; 0.1.0-alpha.6 says that the reply was not sent and keeps
  the text), `request_id_used`; 404 `unknown_issue`; 413; 429
  `too_many`: 6 an hour per address and issue, 30 an hour and 60 a day per
  address, 60 a day per issue, 500 a day in all; 503 without the ledger.
  A refused reply is not counted there, but every try is: 60 an hour per
  address, 500 in all.

The answer has the new `comment` as `GET .../comments` would give it.

## `POST /installer`

The automatic report sent when the user changes the per-app "Set as
installed from Google Play" setting
([ADR 0174](../../docs/decisions/0174-installer-of-record-set-by-the-user.md)),
with the same `X-Report-Key`. The JSON body has exactly these fields, all
required; any other field is refused with 400 `unknown_field`:

| Field | Values |
| --- | --- |
| `package` | An Android package name (as above) |
| `version_code` | A positive integer |
| `cert_sha256` | 64 lowercase hex digits |
| `andruna_version` | As above |
| `trigger` | `dialog` or `setting` |
| `signals` | A list, a subset of `store_intent`, `text`, `exit`; empty unless `trigger` is `dialog` |
| `helped` | `yes`, `no` or `unknown` |

- One issue per package and version code, whose first line is
  `<!-- andruna-installer:<package>:<version_code> -->`, labeled
  `installer-source` and `from-app`, titled with the first 12 hex digits
  of the certificate. The first report opens it (201); a repeat rewrites
  its body (200, `duplicate: true`), never adds a comment.
- The counters live in the hidden second line
  `<!-- andruna-installer-counts:{...} -->` (helped yes, no, unknown;
  trigger dialog, setting; each signal; the first full certificate digest;
  reports per 12-digit certificate prefix; the Andruna versions seen). The
  visible tables are rebuilt from it, and a certificate that differs from
  the majority is flagged. Anything in that line that is not a counter is
  dropped when it is read.
- The issue is found through the KV namespace `INSTALLER_ISSUES` (marker
  to issue number) when it is bound, else, or when the entry is stale, by
  scanning the issues labeled `installer-source`, open or closed.
- The issue holds the package, version code, certificate digest, Andruna
  versions and the counters; no user, device or IP identifier.

## What the worker does to the text

- Control characters are removed (line feeds and tabs stay).
- The description is shown as a quote with Markdown and HTML escaped;
  `@` and `#` get a zero-width space after them and `http:`, `https:` and
  `www.` are broken the same way, so user text cannot mention anyone,
  reference issues, link anywhere or change the page.
- The crash and the log are in code blocks; runs of three or more
  backticks or tildes inside them are broken, so they cannot close their
  block. The log is collapsed in a `<details>` block and loses its oldest
  lines until the issue stays under GitHub's limit of 65,536 characters.
- A crash gets a hidden first line `<!-- andruna-report:<package>:<signature> -->`,
  where the signature is the first 12 hex digits of the SHA-256 of the
  exception type and the top three stack frames (without line numbers),
  or of the exit code. When an open issue labeled `from-app` starts with
  the same line, the report becomes a comment on it.
- Labels: `bug` and `from-app` for crashes and problems, `enhancement`
  and `from-app` for suggestions. The worker creates missing labels the
  first time it runs.

## Rate limits

Counted per hour by the ledger, exactly. Without the ledger they are counted
in the Cache API of the data center that serves the request and are best
effort: requests at the same moment all pass, and Cloudflare does not say that
this cache works on a `workers.dev` address. What was surely not filed is not
counted:

- 5 reports per IP address;
- 1 crash per IP address, app and reason; 2 problems or suggestions per IP
  address, app (or none) and reason.

Installer reports are counted per day instead, the same way: at most 20
per IP address, and 1 per IP address, package, version code and
`helped`. The ledger stores no address, only a keyed hash that changes every
day; the address is never written to an issue.

## `REPORT_KEY` is not a secret from users

The app sends the same key from every installation, and anyone can read
it from the app's files. It only keeps random scanners out. The real
limits are the validation, the rate limits and the token's narrow
permission (issues of one repository). If the key is abused, set a new
one and ship it in the next app version.

## Tests

```sh
cd services/report-worker
node --test
```

Node.js 20 or newer; no packages to install.

## Deployment (the maintainer)

1. **Token.** On GitHub: Settings, Developer settings, Personal access
   tokens, Fine-grained tokens, Generate new token. Resource owner: the
   account that owns `abaye123/andruna`; Repository access: only
   `abaye123/andruna`; Permissions, Repository: **Issues: Read and write**
   (Metadata: read-only is added by itself). Pick an expiry and note it.
2. **Worker.** Install Node.js, then `npm install -g wrangler` and
   `wrangler login` (a free Cloudflare account is enough). In this folder:
   `wrangler deploy`. Wrangler prints the address, for example
   `https://andruna-report.<account>.workers.dev`.
3. **Secrets.** `wrangler secret put GITHUB_TOKEN` (paste the token) and
   `wrangler secret put REPORT_KEY` (paste a long random value, for
   example from `node -e "console.log(crypto.randomUUID()+crypto.randomUUID())"`).
4. **Check.** Without a key the worker answers 401:
   `curl -i -X POST https://andruna-report.<account>.workers.dev/report`.
5. **Labels.** The worker creates `bug`, `enhancement`, `from-app` and
   `installer-source` if they are missing; nothing to do unless the token
   lacks the right.
6. **KV (optional, for installer reports).**
   `wrangler kv namespace create INSTALLER_ISSUES`, put the printed id in
   the commented `[[kv_namespaces]]` block of `wrangler.toml`, and
   `wrangler deploy` again. Without it the worker scans the issues.
7. **KV (needed for pictures).**
   `wrangler kv namespace create REPORT_PICTURES`, put the printed id in its
   commented `[[kv_namespaces]]` block of `wrangler.toml` (keep the block of
   `INSTALLER_ISSUES` if it is in use), and `wrangler deploy`. The token
   needs no new permission. Deploy this before the app version that sends
   pictures; older apps keep working with the new worker.
8. **The ledger (the report center, exact limits, installation files).** Copy the
   `[[durable_objects.bindings]]`, `[[migrations]]` and `[triggers]` blocks
   of `wrangler.toml` into the deployed configuration, if it is a copy, and
   `wrangler deploy`. Nothing has to be created, and the free plan is
   enough. Check: `curl -H "X-Report-Key: <key>" https://<worker>/service`
   answers with `"files":null`, `"issues":true` and `"replies":true`. The
   token needs no new permission. Also copy `invocation_logs = false`; the
   worker's page in the dashboard, Settings, Observability, must show the
   invocation logs off, as they hold addresses and upload tickets. Deploy this before the app version with the report center;
   older apps keep working.
9. **The bucket (installation files), when it is decided.** R2 has to be
   turned on in the Cloudflare dashboard, with a payment method, also for
   the free 10 GB. Then:

   ```sh
   wrangler r2 bucket create andruna-report-files
   wrangler r2 bucket lifecycle add andruna-report-files delete-after-30-days --expire-days 30
   wrangler r2 bucket lifecycle add andruna-report-files abort-uploads --abort-multipart-days 2
   wrangler r2 bucket lifecycle list andruna-report-files
   wrangler r2 bucket dev-url get andruna-report-files
   ```

   The last command must say that public access is off; never turn it on
   and never connect a domain to the bucket. Set the three `FILES_` limits,
   uncomment the `[[r2_buckets]]` block, and `wrangler deploy`. `/service`
   then answers with `files`, and the app offers them at once, without a new
   version. To stop, comment the block out and deploy.
   Cost: 10 GB are free, then about $0.02 per GB and month; downloads are
   free. With the default limits it stays within the free 10 GB.
10. **The app.** Put the address and the key in
   `ui/src/Andruna.Manager.Core/Diagnostics/ReportSender.cs`
   (`ReportEndpoint.Url` and `ReportEndpoint.Key`) and build. Until then
   the Send report buttons stay hidden. A Debug build can point at another
   worker with `ANDRUNA_REPORT_ENDPOINT` and `ANDRUNA_REPORT_KEY`.

Logs: `wrangler tail` shows the worker's errors, including GitHub's
answer when it refuses a request. It also shows the address of every request
while it runs, with the tickets in it: do not keep or share its output. The
kept logs hold only what the worker itself writes.
