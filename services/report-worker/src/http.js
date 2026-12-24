// What the endpoints share: answers, the GitHub client, best-effort limits
// and the ledger (src/ledger.js).

import { randomId } from "./pictures.js";

/** GitHub's answer is waited for this long; the app waits 30 seconds in all. */
const GITHUB_TIMEOUT = 20_000;

const DEFAULT_REPO = "abaye123/andruna";
export const HOUR = 3600;
export const DAY = 24 * HOUR;

/** An answer of the newer endpoints: `{ ok, error, ...fields }`. */
export function answer(status, fields = {}, headers = {}) {
  const ok = status >= 200 && status < 300;
  return new Response(JSON.stringify({ ok, error: null, ...fields }), {
    status,
    headers: { "Content-Type": "application/json; charset=utf-8", "Cache-Control": "no-store", ...headers },
  });
}

export function repository(env) {
  return env.GITHUB_REPO || DEFAULT_REPO;
}

/** A call of GitHub's API, by its whole path. */
export function githubApi(env) {
  return (method, path, json) =>
    fetch(`https://api.github.com${path}`, {
      method,
      headers: {
        Authorization: `Bearer ${env.GITHUB_TOKEN}`,
        Accept: "application/vnd.github+json",
        "X-GitHub-Api-Version": "2022-11-28",
        "User-Agent": "andruna-report-worker",
        ...(json ? { "Content-Type": "application/json" } : {}),
      },
      body: json ? JSON.stringify(json) : undefined,
      signal: AbortSignal.timeout(GITHUB_TIMEOUT),
    });
}

/** A call of GitHub's API below the repository. */
export function github(env) {
  const api = githubApi(env);
  return (method, path, json) => api(method, `/repos/${repository(env)}${path}`, json);
}

export async function logGithub(r) {
  console.error("github", r.status, (await r.text()).slice(0, 500));
}

let bot = null;

/** For tests: forgets which account the worker writes as. */
export function forgetBot() {
  bot = null;
}

/**
 * The account the token belongs to, which writes every issue and comment of
 * the worker. Null when GitHub does not say: then nobody can tell what was
 * written through the app, and whoever asks has to fail.
 */
export async function writer(env, api = githubApi(env)) {
  if (!bot) {
    try {
      const r = await api("GET", "/user");
      bot = r.ok ? ((await r.json()).login ?? null) : null;
    } catch (e) {
      console.error("github user", String(e));
    }
  }
  return bot;
}

/**
 * Counts a request against limits for `window` seconds, all or none.
 * `limitsOf(who)` gives `[{ key, limit }]` for the name the client is counted
 * under. `counted` is for `ledger("refund")`.
 */
export async function allowed(env, ctx, ip, window, limitsOf) {
  if (!env.LEDGER) {
    return { ok: await allow(limitsOf(ip), ctx, window), counted: [] };
  }
  const r = await ledger(env, "allow", { limits: limitsOf(await countedAs(ip, env)), window });
  return { ok: !r.error, counted: r.counted ?? [] };
}

/**
 * The limits of a deployment without the ledger, in the Cache API of the
 * data center that serves the request: best effort only. Requests at the
 * same moment all pass, each data center counts by itself, and Cloudflare
 * does not promise that the cache works on a workers.dev address.
 */
async function allow(limits, ctx, window) {
  const cache = caches.default;
  const now = Math.floor(Date.now() / 1000);
  const entries = [];
  for (const { key, limit } of limits) {
    const req = new Request(`https://rate-limit.invalid/${encodeURIComponent(key)}`);
    const hit = await cache.match(req);
    let count = 0;
    let until = now + window;
    if (hit) {
      const [c, u] = (await hit.text()).split(" ").map(Number);
      if (u > now) {
        count = c;
        until = u;
      }
    }
    if (count >= limit) {
      return false;
    }
    entries.push({ req, count: count + 1, until });
  }
  for (const { req, count, until } of entries) {
    await later(ctx, cache.put(
      req,
      new Response(`${count} ${until}`, { headers: { "Cache-Control": `max-age=${Math.max(1, until - now)}` } }),
    ));
  }
  return true;
}

/** Lets `work` go on after the answer where the runtime can, else waits for it. */
export async function later(ctx, work) {
  if (ctx && ctx.waitUntil) {
    ctx.waitUntil(work);
  } else {
    await work;
  }
}

/** The whole address of an IPv4 client, the /64 network of an IPv6 one (one home, many addresses). */
export function network(ip) {
  if (!ip.includes(":")) {
    return ip;
  }
  const [head, tail] = ip.toLowerCase().split("::");
  const groups = head ? head.split(":") : [];
  if (tail !== undefined) {
    const end = tail ? tail.split(":") : [];
    while (groups.length + end.length < 8) {
      groups.push("0");
    }
    groups.push(...end);
  }
  return groups.slice(0, 4).map((g) => g.replace(/^0+(?=.)/, "")).join(":") + "::/64";
}

export function hex(buffer) {
  return Array.from(new Uint8Array(buffer), (b) => b.toString(16).padStart(2, "0")).join("");
}

export async function sha256(text) {
  return hex(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text)));
}

/**
 * The name the ledger counts a network under: keyed with the worker's own
 * secret and the day, so what is stored is no address and cannot be turned
 * back into one, and says nothing the next day.
 */
export async function countedAs(ip, env, now = Date.now()) {
  const encoder = new TextEncoder();
  const key = await crypto.subtle.importKey("raw", encoder.encode(env.GITHUB_TOKEN), { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  const day = new Date(now).toISOString().slice(0, 10);
  return hex(await crypto.subtle.sign("HMAC", key, encoder.encode(`${day} ${network(ip)}`))).slice(0, 32);
}

/**
 * Asks the ledger, the one place that counts and remembers without races.
 * `name`: "ledger", or "reads" for the object that reads GitHub (src/reads.js).
 */
export async function ledger(env, op, args, name = "ledger") {
  const stub = env.LEDGER.get(env.LEDGER.idFromName(name));
  const r = await stub.fetch("https://ledger.invalid/", { method: "POST", body: JSON.stringify({ op, now: Date.now(), ...args }) });
  if (!r.ok) {
    throw new Error(`ledger ${op}: ${r.status}`);
  }
  return r.json();
}

export { randomId };
