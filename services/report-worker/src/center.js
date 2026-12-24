// The report center's side of the worker (ADR 0266): reading the public
// issues through a cache all users share, and replies from the program.

import { ACTIVITY_PAGE, COMMENTS_PAGE, MAX_ACTIVITY_PAGE, MAX_PAGE, PAGE, activityPage, commentRow, isReport, issueRow, pageOf, searchQuery, wholeIssue } from "./reader.js";
import { HOUR, allow, answer, countedAs, github, githubApi, hex, later, ledger, logGithub, network, repository, sha256 } from "./http.js";
import { parseReply, replyBody, reporterOf, validateReply } from "./replies.js";

const ISSUE_PATH = /^\/issues\/([1-9]\d{0,8})(\/comments|\/replies)?$/;
export const MAX_REPLY_BODY = 16 * 1024;
/** Seconds an answer is given again without asking GitHub. */
const KEPT = { list: 120, issue: 60, activity: 300 };
/** Reads of GitHub per hour: the token allows 5,000, and filing reports must always have its share. */
const READS_PER_NETWORK = 600;
const READS = 3000;
/** GitHub takes 30 searches a minute. */
const SEARCHES_PER_MINUTE = 20;

let bot = null;

/** For tests: forgets which account the worker writes as. */
export function forgetBot() {
  bot = null;
}

export function isCenterPath(path) {
  return path === "/issues" || path === "/activity" || ISSUE_PATH.test(path);
}

/** The account the token belongs to, which writes every issue and comment of the worker; null when GitHub does not say. */
async function writer(env) {
  if (!bot) {
    try {
      const r = await githubApi(env)("GET", "/user");
      bot = r.ok ? ((await r.json()).login ?? null) : null;
    } catch (e) {
      console.error("github user", String(e));
    }
  }
  return bot;
}

export async function center(request, url, ip, env, ctx) {
  const m = ISSUE_PATH.exec(url.pathname);
  if (m?.[2] === "/replies") {
    return request.method === "POST" ? reply(request, Number(m[1]), ip, env, ctx) : answer(405, { error: "method_not_allowed" });
  }
  if (request.method !== "GET") {
    return answer(405, { error: "method_not_allowed" });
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
 * An answer from the shared cache, or made by `load`, which gives the fields
 * or a finished answer (an error, which is not kept). Only what has to ask
 * GitHub counts against the limits: behind one address there can be
 * thousands of users who read the same page.
 */
async function cached(request, name, seconds, ip, ctx, limits, load) {
  const cache = caches.default;
  const key = cacheKey(name);
  let text = null;
  const hit = await cache.match(key);
  if (hit) {
    text = await hit.text();
  } else {
    const reads = [{ key: `read/${network(ip)}`, limit: READS_PER_NETWORK }, { key: "read-all", limit: READS }];
    if (!(await allow(limits, ctx, 60)) || !(await allow(reads, ctx, HOUR))) {
      return answer(429, { error: "too_many" }, { "Retry-After": "120" });
    }
    const made = await load();
    if (made instanceof Response) {
      return made;
    }
    text = JSON.stringify({ ok: true, error: null, ...made });
    await later(ctx, cache.put(key, new Response(text, { headers: { "Cache-Control": `max-age=${seconds}` } })));
  }
  const etag = `"${(await sha256(text)).slice(0, 32)}"`;
  const headers = { ETag: etag, "Cache-Control": "private, no-cache", "Content-Type": "application/json; charset=utf-8" };
  const known = (request.headers.get("If-None-Match") ?? "").split(",").map((t) => t.trim().replace(/^W\//, ""));
  return known.includes(etag) ? new Response(null, { status: 304, headers }) : new Response(text, { status: 200, headers });
}

/** GitHub's refusal as an answer: gone, busy, or failed. */
async function refused(r) {
  if (r.status === 404 || r.status === 410) {
    return answer(404, { error: "unknown_issue" });
  }
  await logGithub(r);
  const wait = r.headers.get("Retry-After");
  return r.status === 429 || (r.status === 403 && (wait || r.headers.get("X-RateLimit-Remaining") === "0"))
    ? answer(429, { error: "too_many" }, { "Retry-After": /^\d+$/.test(wait ?? "") ? wait : "300" })
    : answer(502, { error: "github_error" });
}

async function list(request, url, ip, env, ctx) {
  const state = url.searchParams.get("state") ?? "open";
  const page = pageOf(url.searchParams.get("page"), MAX_PAGE);
  if (!["open", "closed", "all"].includes(state) || page === null) {
    return answer(400, { error: "invalid_query" });
  }
  const query = searchQuery(repository(env), state, url.searchParams.get("q"));
  const name = `list/${page}/${encodeURIComponent(query)}`;
  return cached(request, name, KEPT.list, ip, ctx, [{ key: "search", limit: SEARCHES_PER_MINUTE }], async () => {
    const r = await githubApi(env)("GET", `/search/issues?q=${encodeURIComponent(query)}&sort=updated&order=desc&per_page=${PAGE}&page=${page}`);
    if (!r.ok) {
      return refused(r);
    }
    const found = await r.json();
    const total = Math.min(found.total_count ?? 0, PAGE * MAX_PAGE);
    return { issues: found.items.filter((i) => !i.pull_request).map(issueRow), page, total, more: page * PAGE < total };
  });
}

function issue(request, number, ip, env, ctx) {
  return cached(request, issueKey(number), KEPT.issue, ip, ctx, [], async () => {
    const [r, login] = await Promise.all([github(env)("GET", `/issues/${number}`), writer(env)]);
    if (!r.ok) {
      return refused(r);
    }
    const found = await r.json();
    return found.pull_request ? answer(404, { error: "unknown_issue" }) : { issue: wholeIssue(found, login) };
  });
}

function comments(request, number, url, ip, env, ctx) {
  const page = pageOf(url.searchParams.get("page"), 999);
  if (page === null) {
    return answer(400, { error: "invalid_query" });
  }
  return cached(request, commentsKey(number, page), KEPT.issue, ip, ctx, [], async () => {
    const [r, login] = await Promise.all([github(env)("GET", `/issues/${number}/comments?per_page=${COMMENTS_PAGE}&page=${page}`), writer(env)]);
    if (!r.ok) {
      return refused(r);
    }
    const found = await r.json();
    return { comments: found.map((c) => commentRow(c, login)), page, more: found.length === COMMENTS_PAGE };
  });
}

function activity(request, url, ip, env, ctx) {
  const page = pageOf(url.searchParams.get("page"), MAX_ACTIVITY_PAGE);
  if (page === null) {
    return answer(400, { error: "invalid_query" });
  }
  return cached(request, `activity/${page}`, KEPT.activity, ip, ctx, [], async () => {
    const r = await github(env)("GET", `/issues?state=all&sort=updated&direction=desc&per_page=${ACTIVITY_PAGE}&page=${page}`);
    return r.ok ? activityPage(await r.json()) : refused(r);
  });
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
      return refused(r);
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
      return refused(p);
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
      await later(ctx, Promise.all(pages.map((name) => caches.default.delete(cacheKey(name)))));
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
  if (login && issue.user?.login === login && reporterOf(issue.body) === digest) {
    return "opened";
  }
  if (login && comment > 0) {
    const r = await gh("GET", `/issues/comments/${comment}`);
    const c = r.ok ? await r.json() : null;
    if (c && c.user?.login === login && String(c.issue_url).endsWith(`/issues/${issue.number}`) && reporterOf(c.body) === digest) {
      return "joined";
    }
  }
  return "";
}
