// The installation files of a report (ADR 0266): the ticket a filed report
// gets, the parts the app sends with it, and the end, when the public issue
// says that files were attached. Everything needs the ticket.

import {
  FILES_TICKET_SECONDS,
  FILE_DAYS,
  MAX_FILES,
  MAX_FILES_BYTES,
  PART_BYTES,
  REUSE_DAYS,
  fileEtag,
  fileKey,
  filesMarker,
  filesText,
  manifestKey,
  parsePartPath,
  partCount,
  partSize,
  tooLarge,
} from "./files.js";
import { DAY, answer, countedAs, github, later, ledger, logGithub, randomId } from "./http.js";
import { isTicket } from "./pictures.js";

/** Whether this deployment takes installation files at all. */
export function takesFiles(env) {
  return Boolean(env.REPORT_FILES && env.LEDGER);
}

/** What the app has to know before it offers to attach files; null: it does not offer it. */
export function filesOffer(env) {
  return takesFiles(env) ? { max_bytes: MAX_FILES_BYTES, max_files: MAX_FILES, part_bytes: PART_BYTES, days: FILE_DAYS } : null;
}

/**
 * What the answer to a filed report says about its installation files: an
 * `upload` ticket, or why there is none. The report is already filed, so
 * nothing here may fail the request.
 */
export async function filesTicket(env, files, issue, target, ip) {
  if (files.length === 0) {
    return undefined;
  }
  const none = (error) => ({ upload: null, error });
  if (!takesFiles(env)) {
    return none("not_configured");
  }
  if (tooLarge(files)) {
    return none("too_large");
  }
  try {
    const wanted = await Promise.all(files.map(async (f) => {
      const key = fileKey(f);
      return { ...f, key, stored: await isStored(env.REPORT_FILES, key, f, REUSE_DAYS) };
    }));
    const ticket = randomId();
    const r = await ledger(env, "reserve", {
      ticket, mark: randomId(), files: wanted, address: await countedAs(ip, env), issue: issue.number, url: issue.html_url, target,
    });
    return r.error ? none(r.error) : { upload: ticket, error: null, seconds: FILES_TICKET_SECONDS };
  } catch (e) {
    console.error("files ticket", String(e));
    return none("storage_failed");
  }
}

async function isStored(bucket, key, file, days) {
  const found = await bucket.head(key);
  return Boolean(found) && found.size === file.size && found.etag === fileEtag(file) && Date.now() - found.uploaded.getTime() < days * DAY * 1000;
}

/** Everything below `/files`. The key was checked. */
export async function files(request, url, env, ctx) {
  if (!takesFiles(env)) {
    return answer(503, { error: "not_configured" });
  }
  const ticket = url.searchParams.get("ticket");
  if (!isTicket(ticket)) {
    return answer(400, { error: "invalid_ticket" });
  }
  const at = parsePartPath(url.pathname);
  const route = `${request.method} ${at ? "part" : url.pathname}`;
  switch (route) {
    case "GET /files":
      return state(env, ticket);
    case "PUT part":
      return part(request, env, ctx, ticket, at);
    case "POST /files/finish":
      return finish(env, ctx, ticket, url.searchParams.get("partial") === "1");
    case "DELETE /files":
      return cancel(env, ctx, ticket);
    default:
      return at || ["/files", "/files/finish"].includes(url.pathname)
        ? answer(405, { error: "method_not_allowed" })
        : answer(404, { error: "not_found" });
  }
}

/** Which files and parts are here already, for an upload that goes on after a cut. */
async function state(env, ticket) {
  const { ticket: t } = await ledger(env, "ticket", { ticket });
  if (!t) {
    return answer(404, { error: "unknown_ticket" });
  }
  return answer(200, {
    finished: Boolean(t.result),
    files: t.files.map((f) => ({ stored: f.stored, parts: Object.keys(f.received).map(Number).sort((a, b) => a - b) })),
  });
}

/** One part. Sending it again is harmless, whatever became of the first try. */
async function part(request, env, ctx, ticket, { index, part: n }) {
  const { ticket: t } = await ledger(env, "ticket", { ticket });
  if (!t) {
    return answer(404, { error: "unknown_ticket" });
  }
  const file = t.files[index];
  const size = file ? partSize(file.size, n) : 0;
  if (size === 0 || Number(request.headers.get("Content-Length")) !== size || !request.body) {
    return answer(400, { error: "invalid_part" });
  }
  if (t.result) {
    return answer(409, { error: "finished" });
  }
  if (file.stored) {
    return answer(200);
  }
  const bucket = env.REPORT_FILES;
  let upload = file.upload;
  if (!upload) {
    const created = await bucket.createMultipartUpload(file.key);
    upload = (await ledger(env, "upload", { ticket, index, upload: created.uploadId })).upload;
    if (upload !== created.uploadId) {
      // Another part of the file came at the same moment and was first.
      await later(ctx, abort(env, [{ key: file.key, upload: created.uploadId }]));
    }
    if (!upload) {
      return answer(404, { error: "unknown_ticket" });
    }
  }
  let sent;
  try {
    sent = await bucket.resumeMultipartUpload(file.key, upload).uploadPart(n, request.body);
  } catch (e) {
    console.error("file part", String(e));
    return answer(503, { error: "storage_failed" });
  }
  const { kept } = await ledger(env, "part", { ticket, index, part: n, upload, etag: sent.etag });
  return kept ? answer(200) : answer(404, { error: "unknown_ticket" });
}

/**
 * The end: puts the parts of every file together and adds them to the
 * issue. Until all are here nothing is said in public, unless the app gave
 * up on the rest (`partial`). Repeating it gives the same answer.
 */
async function finish(env, ctx, ticket, partial) {
  const { ticket: t, busy } = await ledger(env, "finish", { ticket });
  if (busy) {
    return answer(409, { error: "in_progress" });
  }
  if (!t) {
    return answer(404, { error: "unknown_ticket" });
  }
  if (t.result) {
    return answer(200, t.result);
  }
  const progress = { stored: [], damaged: [] };
  let ended = false;
  try {
    const bucket = env.REPORT_FILES;
    for (const [i, f] of t.files.entries()) {
      if (f.stored) {
        continue;
      }
      const count = partCount(f.size);
      if (Object.keys(f.received).length < count) {
        continue;
      }
      f.stored = await complete(bucket, f, count);
      progress[f.stored ? "stored" : "damaged"].push(i);
    }
    const here = t.files.filter((f) => f.stored);
    if (here.length < t.files.length && !partial) {
      return answer(409, { error: "incomplete", files: t.files.map((f) => f.stored) });
    }
    if (here.length > 0) {
      await bucket.put(manifestKey(t.issue, t.target), JSON.stringify({
        issue: t.issue,
        url: t.url,
        files: here.map(({ name, size, sha256, key }) => ({ name, size, sha256, key })),
      }, null, 2));
      if (!(await note(env, t, here))) {
        return answer(502, { error: "github_error" });
      }
    }
    const result = { issue: t.issue, url: t.url, files: t.files.map((f) => f.stored) };
    await ledger(env, "finished", { ticket, ...progress, result });
    ended = true;
    await later(ctx, abort(env, t.files.filter((f) => f.upload)));
    return answer(200, result);
  } finally {
    if (!ended) {
      await ledger(env, "finished", { ticket, ...progress });
    }
  }
}

/** Puts the parts of a file together; whether the announced file came out. */
async function complete(bucket, f, count) {
  // Another report, or an earlier try whose answer was lost, may have stored it.
  if (await isStored(bucket, f.key, f, REUSE_DAYS)) {
    return true;
  }
  try {
    const made = await bucket.resumeMultipartUpload(f.key, f.upload)
      .complete(Array.from({ length: count }, (_, p) => ({ partNumber: p + 1, etag: f.received[p + 1] })));
    if (made.size === f.size && made.etag === fileEtag(f)) {
      return true;
    }
    await bucket.delete(f.key);
  } catch (e) {
    console.error("file complete", String(e));
  }
  return false;
}

/** Adds the files to the issue or comment, once; whether they are there now. */
async function note(env, t, here) {
  const gh = github(env);
  const current = await gh("GET", t.target);
  if (!current.ok) {
    await logGithub(current);
    return false;
  }
  const text = (await current.json()).body ?? "";
  if (text.includes(filesMarker(t.mark))) {
    return true;
  }
  const r = await gh("PATCH", t.target, { body: text + filesText(t.mark, here) });
  if (!r.ok) {
    await logGithub(r);
  }
  return r.ok;
}

async function cancel(env, ctx, ticket) {
  const { uploads, cancelled } = await ledger(env, "cancel", { ticket });
  await later(ctx, abort(env, uploads));
  return answer(200, { cancelled });
}

async function abort(env, uploads) {
  for (const { key, upload } of uploads) {
    try {
      await env.REPORT_FILES.resumeMultipartUpload(key, upload).abort();
    } catch (e) {
      // Already gone, or the bucket's own rule removes it.
      console.error("file abort", String(e));
    }
  }
}

/** Daily: what the bucket's lifecycle rule should have deleted, and the uploads nobody finished. */
export async function sweepFiles(env, now = Date.now()) {
  if (!env.LEDGER) {
    return;
  }
  const { uploads } = await ledger(env, "sweep", { now });
  if (!env.REPORT_FILES) {
    return;
  }
  await abort(env, uploads);
  let cursor;
  do {
    const page = await env.REPORT_FILES.list({ cursor });
    const old = page.objects.filter((o) => now - o.uploaded.getTime() >= FILE_DAYS * DAY * 1000).map((o) => o.key);
    if (old.length > 0) {
      await env.REPORT_FILES.delete(old);
    }
    cursor = page.truncated ? page.cursor : undefined;
  } while (cursor);
}
