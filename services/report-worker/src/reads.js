// Reading the public issues from GitHub (ADR 0266). Runs inside one Durable
// Object, "reads", so that there is one place that knows what is being asked
// at this moment: requests for the same page wait for one answer, and what
// reaches GitHub is counted exactly. The cache of the data centers in front
// of it only saves requests; nothing depends on it.

import { ACTIVITY_PAGE, COMMENTS_PAGE, MAX_PAGE, PAGE, activityPage, commentRow, issueRow, wholeIssue } from "./reader.js";
import { githubApi, logGithub, repository, writer } from "./http.js";

const MINUTE = 60 * 1000;
const HOUR = 60 * MINUTE;
/**
 * What of the token's 5,000 calls an hour may go to reading. The rest is for
 * filing reports, replies and files, which must work whoever reads.
 */
export const READS = 2000;
export const READS_PER_NETWORK = 600;
/** GitHub slows a client down that asks more than about 900 times a minute. */
const READS_PER_MINUTE = 600;
/** GitHub takes 30 searches a minute. */
const SEARCHES_PER_MINUTE = 20;
/** When GitHub says that the token has no more than this left, reading waits for the next hour. */
export const RESERVE = 1500;
/** Characters of answers kept in memory. */
const MAX_KEPT = 16 << 20;

export class Reads {
  constructor(storage, env) {
    this.storage = storage;
    this.env = env;
    this.kept = new Map();
    this.size = 0;
    this.loading = new Map();
    this.counts = null;
  }

  /** `{ text }`, or `{ status, error, retry }`. */
  read({ now, name, seconds, kind, args, address }) {
    const kept = this.kept.get(name);
    if (kept && kept.until > now) {
      return { text: kept.text };
    }
    let work = this.loading.get(name);
    if (!work) {
      // Named before anything is waited for: the next request finds it.
      work = this.load(now, kind, args, address).then((r) => {
        // Forgotten meanwhile: what was read may be older than the change.
        if (this.loading.get(name) === work) {
          this.loading.delete(name);
          if (r.text) {
            this.keep(name, r.text, Date.now() + seconds * 1000);
          }
        }
        return r;
      }, (e) => {
        if (this.loading.get(name) === work) {
          this.loading.delete(name);
        }
        console.error("github read", String(e));
        return { status: 502, error: "github_error" };
      });
      this.loading.set(name, work);
    }
    return work;
  }

  /** These pages have changed. */
  forget({ names }) {
    for (const name of names) {
      this.loading.delete(name);
      this.drop(name);
    }
    return {};
  }

  keep(name, text, until) {
    this.drop(name);
    this.kept.set(name, { text, until });
    this.size += text.length;
    for (const oldest of this.kept.keys()) {
      if (this.size <= MAX_KEPT) {
        break;
      }
      this.drop(oldest);
    }
  }

  drop(name) {
    this.size -= this.kept.get(name)?.text.length ?? 0;
    this.kept.delete(name);
  }

  async load(now, kind, args, address) {
    const retry = await this.count(now, address, kind === "list");
    if (retry) {
      return { status: 429, error: "too_many", retry };
    }
    const api = githubApi(this.env);
    const ask = async (method, path) => {
      const r = await api(method, path);
      await this.watch(r);
      return r;
    };
    const made = await LOAD[kind](ask, `/repos/${repository(this.env)}`, this.env, args);
    return made.error ? made : { text: JSON.stringify({ ok: true, error: null, ...made }) };
  }

  /** The counts, read once. */
  state() {
    this.counts ??= this.storage.get("reads").then((c) => c ?? { hour: { until: 0 }, minute: { until: 0 }, paused: 0 }, (e) => {
      this.counts = null;
      throw e;
    });
    return this.counts;
  }

  /** Counts one read; else for how many seconds to wait. From the check to the count nothing is waited for. */
  async count(now, address, search) {
    const c = await this.state();
    if (c.hour.until <= now) {
      c.hour = { until: now + HOUR, n: 0, networks: {} };
    }
    if (c.minute.until <= now) {
      c.minute = { until: now + MINUTE, n: 0, searches: 0 };
    }
    const network = c.hour.networks[address] ?? 0;
    const seconds = (until) => Math.ceil((until - now) / 1000);
    if (c.paused > now) {
      return seconds(c.paused);
    }
    if (c.hour.n >= READS || network >= READS_PER_NETWORK) {
      return seconds(c.hour.until);
    }
    if (c.minute.n >= READS_PER_MINUTE || (search && c.minute.searches >= SEARCHES_PER_MINUTE)) {
      return seconds(c.minute.until);
    }
    c.hour.n++;
    c.hour.networks[address] = network + 1;
    c.minute.n++;
    c.minute.searches += search ? 1 : 0;
    // One row a read: the free plan writes 100,000 a day.
    await this.storage.put("reads", c);
    return 0;
  }

  /** Whoever used the token: when little is left of its hour, that is not for reading. */
  async watch(r) {
    const left = r.headers.get("X-RateLimit-Remaining");
    const reset = Number(r.headers.get("X-RateLimit-Reset")) * 1000;
    if (left !== null && Number(left) < RESERVE && reset > 0 && r.headers.get("X-RateLimit-Resource") !== "search") {
      const c = await this.state();
      if (c.paused < reset) {
        c.paused = reset;
        await this.storage.put("reads", c);
      }
    }
  }
}

/** Each gives the fields of the answer, or `{ status, error }`. */
const LOAD = {
  async list(ask, repo, env, { query, page }) {
    const [r, login] = await Promise.all([ask("GET", `/search/issues?q=${encodeURIComponent(query)}&sort=updated&order=desc&per_page=${PAGE}&page=${page}`), writer(env, ask)]);
    if (!r.ok) {
      return refusal(r);
    }
    if (!login) {
      return UNKNOWN_WRITER;
    }
    const found = await r.json();
    const total = Math.min(found.total_count ?? 0, PAGE * MAX_PAGE);
    return { issues: found.items.filter((i) => !i.pull_request).map((i) => issueRow(i, login)), page, total, more: page * PAGE < total };
  },

  async issue(ask, repo, env, { number }) {
    const [r, login] = await Promise.all([ask("GET", `${repo}/issues/${number}`), writer(env, ask)]);
    if (!r.ok) {
      return refusal(r);
    }
    const found = await r.json();
    if (found.pull_request) {
      return { status: 404, error: "unknown_issue" };
    }
    return login ? { issue: wholeIssue(found, login) } : UNKNOWN_WRITER;
  },

  async comments(ask, repo, env, { number, page }) {
    const [r, login] = await Promise.all([ask("GET", `${repo}/issues/${number}/comments?per_page=${COMMENTS_PAGE}&page=${page}`), writer(env, ask)]);
    if (!r.ok) {
      return refusal(r);
    }
    const found = await r.json();
    return login ? { comments: found.map((c) => commentRow(c, login)), page, more: found.length === COMMENTS_PAGE } : UNKNOWN_WRITER;
  },

  async activity(ask, repo, env, { page }) {
    const [r, login] = await Promise.all([ask("GET", `${repo}/issues?state=all&sort=updated&direction=desc&per_page=${ACTIVITY_PAGE}&page=${page}`), writer(env, ask)]);
    if (!r.ok) {
      return refusal(r);
    }
    return login ? activityPage(await r.json(), login) : UNKNOWN_WRITER;
  },
};

/** Without the account's name nobody can tell what came through the app from what a stranger wrote. */
const UNKNOWN_WRITER = { status: 502, error: "github_error" };

/** GitHub's refusal: gone, busy, or failed. */
export async function refusal(r) {
  if (r.status === 404 || r.status === 410) {
    return { status: 404, error: "unknown_issue" };
  }
  await logGithub(r);
  const wait = r.headers.get("Retry-After");
  return r.status === 429 || (r.status === 403 && (wait || r.headers.get("X-RateLimit-Remaining") === "0"))
    ? { status: 429, error: "too_many", retry: /^\d+$/.test(wait ?? "") ? Number(wait) : 300 }
    : { status: 502, error: "github_error" };
}
