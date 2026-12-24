// The report center's side of the worker (ADR 0266): reading the public
// issues through a cache all users share, and replies from the program.

import { COMMENTS_PAGE, MAX_ACTIVITY_PAGE, MAX_PAGE, commentRow, isReport, pageOf, searchQuery } from "./reader.js";
import { answer, countedAs, forgetBot, github, hex, later, ledger, repository, sha256, writer } from "./http.js";
import { parseReply, replyBody, reporterOf, validateReply } from "./replies.js";
import { refusal } from "./reads.js";

export { forgetBot };

const ISSUE_PATH = /^\/issues\/([1-9]\d{0,8})(\/comments|\/replies)?$/;
export const MAX_REPLY_BODY = 16 * 1024;
/** Seconds an answer is given again without asking GitHub. */
const KEPT = { list: 120, issue: 60, activity: 300 };

export function isCenterPath(path) {
  return path === "/issues" || path === "/activity" || ISSUE_PATH.test(path);
}

export async function center(request, url, ip, env, ctx) {
  const m = ISSUE_PATH.exec(url.pathname);
  if (m?.[2] === "/replies") {
    return request.method === "POST" ? reply(request, Number(m[1]), ip, env, ctx) : answer(405, { error: "method_not_allowed" });
  }
  if (request.method !== "GET") {
    return answer(405, { error: "method_not_allowed" });
  }
  if (!env.LEDGER) {
    // Nothing else could keep the readers from using up the token.
    return answer(503, { error: "not_configured" });
  }
  if (m) {
    return m[2] ? comments(request, Number(m[1]), url, ip, env, ctx) : issue(request, Number(m[1]), ip, env, ctx);
  }
  return url.pathname === "/activity" ? activity(request, url, ip, env, ctx) : list(request, url, ip, env, ctx);
}

const cacheKey = (name) => new Request(`https://issues-cache.invalid/${name}`);
const issueKey = (n) => `issue/${n}`;
const commentsKey = (n, page) => `comments/${n}/${page}`;

/**
 * An answer from the cache of this data center, or from the one object that
 * reads GitHub (src/reads.js). Only what has to ask GitHub counts against
 * the limits: behind one address there can be thousands of users who read
 * the same page.
 */
async function cached(request, name, seconds, ip, env, ctx, kind, args) {
  const cache = caches.default;
  const key = cacheKey(name);
  const hit = await cache.match(key);
  let text = hit ? await hit.text() : null;
  if (!hit) {
    const r = await ledger(env, "read", { name, seconds, kind, args, address: await countedAs(ip, env) }, "reads");
    if (r.error) {
      return failed(r);
    }
    text = r.text;
    await later(ctx, cache.put(key, new Response(text, { headers: { "Cache-Control": `max-age=${seconds}` } })));
  }
  const etag = `"${(await sha256(text)).slice(0, 32)}"`;
  const headers = { ETag: etag, "Cache-Control": "private, no-cache", "Content-Type": "application/json; charset=utf-8" };
  const known = (request.headers.get("If-None-Match") ?? "").split(",").map((t) => t.trim().replace(/^W\//, ""));
  return known.includes(etag) ? new Response(null, { status: 304, headers }) : new Response(text, { status: 200, headers });
}

function failed({ status, error, retry }) {
  return answer(status, { error }, retry ? { "Retry-After": String(retry) } : {});
}

async function list(request, url, ip, env, ctx) {
  const state = url.searchParams.get("state") ?? "open";
  const page = pageOf(url.searchParams.get("page"), MAX_PAGE);
  if (!["open", "closed", "all"].includes(state) || page === null) {
    return answer(400, { error: "invalid_query" });
  }
  const query = searchQuery(repository(env), state, url.searchParams.get("q"));
  return cached(request, `list/${page}/${encodeURIComponent(query)}`, KEPT.list, ip, env, ctx, "list", { query, page });
}

function issue(request, number, ip, env, ctx) {
  return cached(request, issueKey(number), KEPT.issue, ip, env, ctx, "issue", { number });
}

function comments(request, number, url, ip, env, ctx) {
  const page = pageOf(url.searchParams.get("page"), 999);
  return page === null
    ? answer(400, { error: "invalid_query" })
    : cached(request, commentsKey(number, page), KEPT.issue, ip, env, ctx, "comments", { number, page });
}

function activity(request, url, ip, env, ctx) {
  const page = pageOf(url.searchParams.get("page"), MAX_ACTIVITY_PAGE);
  return page === null
    ? answer(400, { error: "invalid_query" })
    : cached(request, `activity/${page}`, KEPT.activity, ip, env, ctx, "activity", { page });
}

/** A reply from the program: one comment, whatever happens to the answer on its way back. */
async function reply(request, number, ip, env, ctx) {
  if (!env.LEDGER) {
    return answer(503, { error: "not_configured" });
  }
  if (Number(request.headers.get("Content-Length") || "0") > MAX_REPLY_BODY) {
    return answer(413, { error: "too_large" });
  }
  const raw = await request.arrayBuffer();
  if (raw.byteLength > MAX_REPLY_BODY) {
    return answer(413, { error: "too_large" });
  }
  let input;
  try {
    input = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(raw));
  } catch {
    return answer(400, { error: "bad_json" });
  }
  const checked = validateReply(input);
  if (!checked.ok) {
    return answer(400, { error: checked.error });
  }
  const { id, text, secret, comment } = checked.reply;
  const entry = { issue: number, id };
  const turn = await ledger(env, "reply", { ...entry, hash: await sha256(text), address: await countedAs(ip, env) });
  if (turn.error) {
    return answer(turn.error === "too_many" ? 429 : 400, { error: turn.error });
  }
  if (turn.busy) {
    return answer(409, { error: "in_progress" });
  }
  if (turn.done) {
    return answer(200, turn.done);
  }

  // Until the comment is asked for, a failure surely posted nothing, unless
  // this is another try of a request that may have.
  const gh = github(env);
  let posted = Boolean(turn.check);
  let result = null;
  let count = 0;
  try {
    const mark = (await sha256(`${number} ${id}`)).slice(0, 32);
    const login = await writer(env);
    if (!login) {
      // An earlier try could not be recognized, nor the reporter.
      return answer(502, { error: "github_error" });
    }
    if (turn.check) {
      const found = await findReply(gh, number, mark, login, turn.check);
      if (found === undefined) {
        return answer(502, { error: "github_error" });
      }
      if (found) {
        result = { comment: commentRow(found, login) };
        return answer(200, result);
      }
      posted = false;
    }
    // Fresh, not from the cache: it may have been locked a moment ago.
    const r = await gh("GET", `/issues/${number}`);
    if (!r.ok) {
      return failed(await refusal(r));
    }
    const target = await r.json();
    count = target.comments ?? 0;
    if (!isReport(target)) {
      return answer(403, { error: "not_a_report" });
    }
    if (target.locked) {
      return answer(403, { error: "locked" });
    }
    const reporter = secret ? await proven(gh, target, comment, secret, login) : "";
    posted = true;
    const p = await gh("POST", `/issues/${number}/comments`, { body: replyBody(text, mark, reporter) });
    if (!p.ok) {
      // 4xx: GitHub did not take it. 5xx: nobody knows.
      posted = p.status >= 500;
      return failed(await refusal(p));
    }
    result = { comment: commentRow(await p.json(), login) };
    return answer(201, result);
  } catch (e) {
    console.error("reply", String(e));
    return answer(502, { error: "github_error" });
  } finally {
    await ledger(env, "replied", { ...entry, result, refused: !result && !posted });
    if (result) {
      // Who replied reads the page again at once.
      const pages = [issueKey(number), commentsKey(number, Math.floor(count / COMMENTS_PAGE) + 1), "activity/1"];
      await later(ctx, Promise.all([ledger(env, "forget", { names: pages }, "reads"), ...pages.map((name) => caches.default.delete(cacheKey(name)))]));
    }
  }
}

/** The comment an earlier try may have posted: found, null, or undefined when GitHub does not say. */
async function findReply(gh, number, mark, login, since) {
  const from = encodeURIComponent(new Date(since - 5 * 60 * 1000).toISOString());
  for (let page = 1; page <= 10; page++) {
    const r = await gh("GET", `/issues/${number}/comments?since=${from}&per_page=100&page=${page}`);
    if (!r.ok) {
      return undefined;
    }
    const found = await r.json();
    const mine = found.find((c) => c.user?.login === login && parseReply(c.body)?.mark === mark);
    if (mine) {
      return mine;
    }
    if (found.length < 100) {
      return null;
    }
  }
  return undefined;
}

/**
 * What the secret proves: "opened" when the issue carries its hash, "joined"
 * when the named comment on this issue does, else nothing. Both must be
 * written by this worker's account.
 */
async function proven(gh, issue, comment, secret, login) {
  const digest = hex(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(secret)));
  if (issue.user?.login === login && reporterOf(issue.body) === digest) {
    return "opened";
  }
  if (comment > 0) {
    const r = await gh("GET", `/issues/comments/${comment}`);
    const c = r.ok ? await r.json() : null;
    if (c && c.user?.login === login && String(c.issue_url).endsWith(`/issues/${issue.number}`) && reporterOf(c.body) === digest) {
      return "joined";
    }
  }
  return "";
}
