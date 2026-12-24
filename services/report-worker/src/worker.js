// Andruna's report worker (ADR 0161): takes a problem report or a
// suggestion from the Andruna app and files it as an issue on the public
// GitHub repository, so that users need no GitHub account.
//
// Secrets (set with `wrangler secret put`, never in wrangler.toml):
//   GITHUB_TOKEN  fine-grained token, Issues read and write on the one
//                 repository only.
//   REPORT_KEY    the value the app sends in X-Report-Key.
//
// Optional binding: INSTALLER_ISSUES, a Workers KV namespace that maps an
// installer report's marker to its issue number (ADR 0174). Without it the
// worker finds the issue by scanning.
//
// Optional binding: REPORT_PICTURES, a Workers KV namespace that holds the
// pictures of reports (ADR 0261). Without it reports are filed without
// pictures, and the answer says so.
//
// Optional bindings: REPORT_FILES, a private R2 bucket for the installation
// files of reports, and LEDGER, the Durable Object of src/ledger.js that
// counts and remembers (ADR 0266). Without both, no files are taken; without
// LEDGER there are no replies and no reading of issues either, and the limits
// of reports are best effort. GET /service tells the app.
//
// REPORT_KEY ships inside the app, so anyone can read it from the binary.
// It is not authentication: it only keeps casual scanners and drive-by
// requests out. The protection against abuse is the validation, the rate
// limits and the narrow token below.

import {
  LABELS,
  MAX_BODY_BYTES,
  MAX_ISSUE_BODY,
  body,
  hasMarker,
  marker,
  rateLimits,
  signature,
  signatureSource,
  title,
  validate,
} from "./report.js";
import {
  LABELS as INSTALLER_LABELS,
  addReport,
  emptyCounts,
  installerBody,
  installerMarker,
  installerRateLimits,
  installerTitle,
  parseCounts,
  validateInstaller,
} from "./installer.js";

import {
  MAX_UPLOAD_BYTES,
  PICTURES_ROOM,
  announcedPictures,
  inspectPicture,
  isTicket,
  parsePicturePath,
  picturesMarker,
  picturesText,
  randomId,
} from "./pictures.js";

import { center, isCenterPath } from "./center.js";
import { announcedFiles, filesRoom } from "./files.js";
import { DAY, HOUR, allowed, answer, countedAs, github, ledger, logGithub, writer } from "./http.js";
import { Ledger } from "./ledger.js";
import { reporterHash, reporterMarker, reporterOf, requestId } from "./replies.js";
import { files, filesOffer, filesTicket, sweepFiles } from "./upload.js";

const LABEL_COLORS = {
  bug: "d73a4a",
  enhancement: "a2eeef",
  "from-app": "5319e7",
  "installer-source": "fbca04",
};
/** How long the app has to upload the pictures of a report it just sent. */
const TICKET_SECONDS = 600;
/** Pictures are deleted by KV after this long. */
const PICTURE_SECONDS = 180 * DAY;
const PICTURE_TYPES = { png: "image/png", jpg: "image/jpeg" };

let labelsChecked = false;

export { Ledger };

export default {
  async fetch(request, env, ctx) {
    try {
      return await handle(request, env, ctx);
    } catch (e) {
      console.error("report worker failed", e && e.stack ? e.stack : String(e));
      return reply(500, { error: "internal" });
    }
  },

  /** Daily (wrangler.toml, [triggers]): deletes installation files that are too old. */
  async scheduled(event, env, ctx) {
    ctx.waitUntil(sweepFiles(env));
  },
};

async function handle(request, env, ctx) {
  const url = new URL(request.url);
  const picture = parsePicturePath(url.pathname);
  if (picture) {
    return servePicture(request, picture, env);
  }
  const isFiles = url.pathname === "/files" || url.pathname.startsWith("/files/");
  const isNew = isFiles || url.pathname === "/service" || isCenterPath(url.pathname);
  if (!isNew && !["/report", "/feedback", "/installer", "/pictures"].includes(url.pathname)) {
    return reply(404, { error: "not_found" });
  }
  if (!isNew && request.method !== "POST") {
    return reply(405, { error: "method_not_allowed" });
  }
  if (!env.GITHUB_TOKEN || !env.REPORT_KEY) {
    return reply(503, { error: "not_configured" });
  }
  if (!timingSafeEqual(request.headers.get("X-Report-Key") || "", env.REPORT_KEY)) {
    return reply(401, { error: "unauthorized" });
  }

  // The IP is used for the rate limits only and never stored with a report.
  const ip = request.headers.get("CF-Connecting-IP") || "unknown";
  if (isFiles) {
    return files(request, url, env, ctx);
  }
  if (url.pathname === "/service") {
    return request.method === "GET"
      ? answer(200, { files: filesOffer(env), issues: Boolean(env.LEDGER), replies: Boolean(env.LEDGER) })
      : answer(405, { error: "method_not_allowed" });
  }
  if (isNew) {
    return center(request, url, ip, env, ctx);
  }

  const maxBytes = url.pathname === "/pictures" ? MAX_UPLOAD_BYTES : MAX_BODY_BYTES;
  const declared = Number(request.headers.get("Content-Length") || "0");
  if (declared > maxBytes) {
    return reply(413, { error: "too_large" });
  }
  const raw = await request.arrayBuffer();
  if (raw.byteLength > maxBytes) {
    return reply(413, { error: "too_large" });
  }

  if (url.pathname === "/pictures") {
    return pictures(request, raw, url, ip, env, ctx);
  }

  let input;
  try {
    input = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(raw));
  } catch {
    return reply(400, { error: "bad_json" });
  }

  if (url.pathname === "/installer") {
    return installer(input, ip, env, ctx);
  }

  const checked = validate(url.pathname, input);
  if (!checked.ok) {
    return reply(400, { error: checked.error });
  }
  const report = checked.report;
  const count = announcedPictures(input);
  if (count === null) {
    return reply(400, { error: "invalid_pictures" });
  }
  const attached = announcedFiles(input);
  if (attached === null) {
    return reply(400, { error: "invalid_installation_files" });
  }
  const reporter = reporterHash(input);
  if (reporter === null) {
    return reply(400, { error: "invalid_reporter" });
  }
  const id = requestId(input);
  if (id === null) {
    return reply(400, { error: "invalid_request_id" });
  }
  const limitsOf = (who) => rateLimits(who, report);
  let counted = [];
  /** Since when an earlier try of this report may have been filed; undefined: there was none. */
  let since;
  const remembers = Boolean(reporter && env.LEDGER);
  if (remembers) {
    const turn = await ledger(env, "report", { reporter, id, limits: limitsOf(await countedAs(ip, env)), window: HOUR });
    if (turn.done) {
      return reply(200, turn.done);
    }
    if (turn.error || turn.busy) {
      return turn.busy ? reply(409, { error: "in_progress" }) : reply(turn.error === "too_many" ? 429 : 409, { error: turn.error });
    }
    since = turn.check;
  } else {
    const turn = await allowed(env, ctx, ip, HOUR, limitsOf);
    if (!turn.ok) {
      return reply(429, { error: "too_many" });
    }
    counted = turn.counted;
  }

  // What nobody knows stays remembered and counted; what surely was not filed does not.
  let end = { unknown: true };
  try {
    end = await file(env, report, reporter, { count, attached, ip, since });
    return end.response;
  } finally {
    const refused = !end.result && !end.unknown;
    try {
      if (remembers) {
        await ledger(env, "reported", { reporter, result: end.result ?? null, refused });
      } else if (refused && counted.length > 0) {
        await ledger(env, "refund", { counted });
      }
    } catch (e) {
      // The report may be filed: the app must hear that, and the next try looks for it.
      console.error("report ledger", String(e));
    }
  }
}

/**
 * Files a report: `{ response, result }`, or `{ response, unknown }` when it
 * was not filed, `unknown` when GitHub may have it all the same.
 */
async function file(env, report, reporter, { count, attached, ip, since }) {
  const proof = reporter ? reporterMarker(reporter) : "";
  const maxText = MAX_ISSUE_BODY - (count > 0 ? PICTURES_ROOM : 0) - filesRoom(attached);

  const gh = github(env);
  /** The answer to a filed report; what a report did not ask about is left out. */
  const filed = async (status, issue, target, duplicate, comment, comments = 0) => {
    const result = {
      issue: issue.number,
      url: issue.html_url,
      duplicate,
      pictures: await pictureTicket(env, count, issue, target),
      files: await filesTicket(env, attached, issue, target, ip),
      follow: reporter ? { comment, comments } : undefined,
    };
    return { response: reply(status, result), result };
  };
  if (since !== undefined) {
    let first;
    try {
      first = await findFiled(gh, reporter, since, report, await writer(env));
    } catch (e) {
      console.error("report search", String(e));
    }
    if (first === undefined) {
      return { response: reply(502, { error: "github_error" }), unknown: true };
    }
    if (first) {
      const target = first.comment ? `/issues/comments/${first.comment}` : `/issues/${first.issue.number}`;
      return filed(200, first.issue, target, Boolean(first.comment), first.comment, first.issue.comments ?? 0);
    }
  }

  let posted = false;
  try {
    await labelled(gh);
    const source = signatureSource(report);
    const mark = source ? marker(report.package, await signature(source)) : "";
    const existing = mark ? await findOpenIssue(gh, mark) : null;
    posted = true;
    const r = existing
      ? await gh("POST", `/issues/${existing.number}/comments`, { body: body(report, proof, maxText) })
      : await gh("POST", "/issues", {
        title: title(report),
        body: body(report, [mark, proof].filter(Boolean).join("\n"), maxText),
        labels: LABELS[report.kind],
      });
    if (!r.ok) {
      // 4xx: GitHub did not take it. 5xx: nobody knows.
      return { response: await githubFailed(r), unknown: r.status >= 500 };
    }
    const made = await r.json();
    return existing
      ? await filed(200, existing, `/issues/comments/${made.id}`, true, made.id, (existing.comments ?? 0) + 1)
      : await filed(201, made, `/issues/${made.number}`, false, null);
  } catch (e) {
    console.error("report", String(e));
    return { response: reply(502, { error: "github_error" }), unknown: posted };
  }
}

/**
 * What an earlier try of this report filed: `{ issue, comment }`, null when
 * there is nothing, undefined when GitHub does not say. Only the worker's own
 * account counts: anybody can copy the hidden line.
 */
async function findFiled(gh, reporter, since, report, login) {
  if (!login) {
    return undefined;
  }
  const from = new Date(since - 5 * 60 * 1000).toISOString();
  const search = async (path) => {
    for (let page = 1; page <= 5; page++) {
      const r = await gh("GET", `${path}&sort=created&direction=desc&per_page=100&page=${page}`);
      if (!r.ok) {
        await logGithub(r);
        return undefined;
      }
      const items = await r.json();
      const found = items.find((i) => i.user?.login === login && reporterOf(i.body) === reporter);
      if (found) {
        return found;
      }
      if (items.length < 100 || items.at(-1).created_at < from) {
        return null;
      }
    }
    return undefined;
  };
  const issue = await search("/issues?state=all&labels=from-app");
  if (issue || issue === undefined) {
    return issue && { issue, comment: null };
  }
  if (report.kind !== "crash") {
    return null;
  }
  const comment = await search(`/issues/comments?since=${encodeURIComponent(from)}`);
  if (!comment) {
    return comment;
  }
  const r = await gh("GET", `/issues/${/\d+$/.exec(comment.issue_url)[0]}`);
  return r.ok ? { issue: await r.json(), comment: comment.id } : undefined;
}

/**
 * What the answer to a filed report says about its pictures: an `upload`
 * ticket, or why there is none. The report is already filed, so nothing
 * here may fail the request: the app would send the report again.
 */
async function pictureTicket(env, count, issue, target) {
  if (count === 0) {
    return undefined;
  }
  if (!env.REPORT_PICTURES) {
    return { upload: null, error: "not_configured" };
  }
  const ticket = randomId();
  const ids = Array.from({ length: count }, randomId);
  try {
    await env.REPORT_PICTURES.put(
      `ticket:${ticket}`,
      JSON.stringify({ issue: issue.number, url: issue.html_url, target, ids }),
      { expirationTtl: TICKET_SECONDS },
    );
  } catch (e) {
    console.error("picture ticket", String(e));
    return { upload: null, error: "storage_failed" };
  }
  return { upload: ticket, error: null };
}

/**
 * The pictures of a report that was just filed: all of them in one
 * multipart request with the ticket from the report's answer. Their names
 * were fixed with the ticket, so a repeated request cannot add more, and
 * one whose pictures are already shown changes nothing.
 */
async function pictures(request, raw, url, ip, env, ctx) {
  const kv = env.REPORT_PICTURES;
  if (!kv) {
    return reply(503, { error: "not_configured" });
  }
  const ticket = url.searchParams.get("ticket");
  if (!isTicket(ticket)) {
    return reply(400, { error: "invalid_ticket" });
  }
  if (!(await allowed(env, ctx, ip, HOUR, (who) => [{ key: `pictures/${who}`, limit: 10 }])).ok) {
    return reply(429, { error: "too_many" });
  }
  const filed = await kv.get(`ticket:${ticket}`, "json");
  if (!filed) {
    return reply(404, { error: "unknown_ticket" });
  }

  let files;
  try {
    const type = request.headers.get("Content-Type") || "";
    files = (await new Response(raw, { headers: { "Content-Type": type } }).formData()).getAll("picture");
  } catch {
    return reply(400, { error: "bad_form" });
  }
  if (files.length !== filed.ids.length || files.some((f) => typeof f === "string")) {
    return reply(400, { error: "invalid_pictures" });
  }
  const checked = [];
  for (const file of files) {
    const bytes = new Uint8Array(await file.arrayBuffer());
    const found = inspectPicture(bytes);
    if (!found.ok) {
      return reply(400, { error: found.error });
    }
    checked.push({ bytes, type: found.type });
  }

  const gh = github(env);
  const current = await gh("GET", filed.target);
  if (!current.ok) {
    return githubFailed(current);
  }
  const text = (await current.json()).body ?? "";
  const done = { issue: filed.issue, url: filed.url };
  if (text.includes(picturesMarker(filed.ids))) {
    return reply(200, done);
  }

  const keys = filed.ids.map((id) => `picture:${id}`);
  try {
    await Promise.all(
      checked.map(({ bytes, type }, i) =>
        kv.put(keys[i], bytes, { expirationTtl: PICTURE_SECONDS, metadata: { type } }),
      ),
    );
  } catch (e) {
    console.error("picture store", String(e));
    await forget(kv, keys);
    return reply(503, { error: "storage_failed" });
  }
  let r;
  try {
    r = await gh("PATCH", filed.target, {
      body: text + picturesText(url.origin, filed.ids, checked.map((c) => c.type)),
    });
  } catch (e) {
    // No answer: the issue may show them or not.
    console.error("picture issue", String(e));
    const shown = await isShown(gh, filed);
    if (shown === false) {
      await forget(kv, keys);
    }
    return shown ? reply(200, done) : reply(502, { error: "github_error" });
  }
  if (!r.ok) {
    // Not shown anywhere, so not kept either.
    await forget(kv, keys);
    return githubFailed(r);
  }
  return reply(200, done);
}

/** Whether the issue shows the pictures of `filed`; null when GitHub does not say. */
async function isShown(gh, filed) {
  try {
    const r = await gh("GET", filed.target);
    return r.ok ? ((await r.json()).body ?? "").includes(picturesMarker(filed.ids)) : null;
  } catch {
    return null;
  }
}

async function forget(kv, keys) {
  const results = await Promise.allSettled(keys.map((k) => kv.delete(k)));
  for (const r of results.filter((x) => x.status === "rejected")) {
    // KV still drops the picture when it expires.
    console.error("picture delete", String(r.reason));
  }
}

/** One stored picture, as an image and nothing else. */
async function servePicture(request, { id, type }, env) {
  if (request.method !== "GET" && request.method !== "HEAD") {
    return reply(405, { error: "method_not_allowed" });
  }
  const found = env.REPORT_PICTURES
    ? await env.REPORT_PICTURES.getWithMetadata(`picture:${id}`, "arrayBuffer")
    : { value: null, metadata: null };
  if (!found.value || found.metadata?.type !== type) {
    return reply(404, { error: "not_found" });
  }
  return new Response(request.method === "HEAD" ? null : found.value, {
    headers: {
      "Content-Type": PICTURE_TYPES[type],
      "Content-Length": String(found.value.byteLength),
      "X-Content-Type-Options": "nosniff",
      "Content-Security-Policy": "default-src 'none'; sandbox",
      "Cross-Origin-Resource-Policy": "cross-origin",
      "X-Robots-Tag": "noindex",
      // Short, so that a deleted picture goes away.
      "Cache-Control": "public, max-age=3600",
    },
  });
}

/**
 * An installer report (ADR 0174): one issue per package and version code,
 * whose counters are updated in place; no comment per report.
 */
async function installer(input, ip, env, ctx) {
  const checked = validateInstaller(input);
  if (!checked.ok) {
    return reply(400, { error: checked.error });
  }
  const report = checked.report;

  if (!(await allowed(env, ctx, ip, DAY, (who) => installerRateLimits(who, report))).ok) {
    return reply(429, { error: "too_many" });
  }

  const gh = await labelled(github(env));
  const mark = installerMarker(report.package, report.versionCode);
  const existing = await findInstallerIssue(gh, env.INSTALLER_ISSUES, mark);
  if (existing) {
    const counts = addReport(parseCounts(existing.body) ?? emptyCounts(), report);
    const r = await gh("PATCH", `/issues/${existing.number}`, {
      body: installerBody(report.package, report.versionCode, counts),
    });
    if (!r.ok) {
      return githubFailed(r);
    }
    return reply(200, { issue: existing.number, url: existing.html_url, duplicate: true });
  }

  const r = await gh("POST", "/issues", {
    title: installerTitle(report),
    body: installerBody(report.package, report.versionCode, addReport(emptyCounts(), report)),
    labels: INSTALLER_LABELS,
  });
  if (!r.ok) {
    return githubFailed(r);
  }
  const issue = await r.json();
  if (env.INSTALLER_ISSUES) {
    await env.INSTALLER_ISSUES.put(mark, String(issue.number));
  }
  return reply(201, { issue: issue.number, url: issue.html_url, duplicate: false });
}

/**
 * The issue (open or closed) whose first line is `mark`: through the KV
 * map when it has the marker, else by scanning the issues labeled
 * `installer-source`. The KV entry is written on a scan hit.
 */
async function findInstallerIssue(gh, kv, mark) {
  if (kv) {
    const number = Number(await kv.get(mark));
    if (Number.isSafeInteger(number) && number > 0) {
      const r = await gh("GET", `/issues/${number}`);
      if (r.ok) {
        const issue = await r.json();
        if (hasMarker(issue.body, mark)) {
          return issue;
        }
      }
    }
  }
  for (let page = 1; page <= 10; page++) {
    const r = await gh("GET", `/issues?state=all&labels=installer-source&per_page=100&page=${page}`);
    if (!r.ok) {
      return null;
    }
    const issues = await r.json();
    const found = issues.find((i) => !i.pull_request && hasMarker(i.body, mark));
    if (found) {
      if (kv) {
        await kv.put(mark, String(found.number));
      }
      return found;
    }
    if (issues.length < 100) {
      return null;
    }
  }
  return null;
}

/** The GitHub client, after making sure once that the labels reports use exist. */
async function labelled(gh) {
  if (!labelsChecked) {
    await ensureLabels(gh);
    labelsChecked = true;
  }
  return gh;
}

/**
 * The answer the app reads: `{ ok, issue, url, duplicate, error }`, and
 * `pictures`, `files` and `follow` when the report asked for them.
 */
function reply(status, fields) {
  const ok = status >= 200 && status < 300;
  const payload = {
    ok,
    issue: fields.issue ?? null,
    url: fields.url ?? null,
    duplicate: fields.duplicate ?? false,
    error: ok ? null : fields.error,
    ...(fields.pictures ? { pictures: fields.pictures } : {}),
    ...(fields.files ? { files: fields.files } : {}),
    ...(fields.follow ? { follow: fields.follow } : {}),
  };
  return new Response(JSON.stringify(payload), {
    status,
    headers: { "Content-Type": "application/json; charset=utf-8", "Cache-Control": "no-store" },
  });
}

async function githubFailed(r) {
  await logGithub(r);
  return reply(502, { error: "github_error" });
}

/** Creates the labels reports use when the repository lacks them. */
async function ensureLabels(gh) {
  for (const name of Object.keys(LABEL_COLORS)) {
    const r = await gh("GET", `/labels/${encodeURIComponent(name)}`);
    if (r.status === 404) {
      await gh("POST", "/labels", { name, color: LABEL_COLORS[name] });
    }
  }
}

/** The open issue from the app whose first line is `mark`, or null. */
async function findOpenIssue(gh, mark) {
  for (let page = 1; page <= 5; page++) {
    const r = await gh("GET", `/issues?state=open&labels=from-app&per_page=100&page=${page}`);
    if (!r.ok) {
      return null;
    }
    const issues = await r.json();
    const found = issues.find((i) => !i.pull_request && hasMarker(i.body, mark));
    if (found) {
      return found;
    }
    if (issues.length < 100) {
      return null;
    }
  }
  return null;
}

function timingSafeEqual(a, b) {
  const x = new TextEncoder().encode(a);
  const y = new TextEncoder().encode(b);
  let diff = x.length ^ y.length;
  for (let i = 0; i < Math.max(x.length, y.length); i++) {
    diff |= (x[i] ?? 0) ^ (y[i] ?? 0);
  }
  return diff === 0;
}
