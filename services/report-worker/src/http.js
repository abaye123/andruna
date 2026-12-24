// What the endpoints share: answers, the GitHub client, best-effort limits
// and the ledger (src/ledger.js).

import { randomId } from "./pictures.js";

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

/**
 * Counts this request against each limit for `window` seconds, in the
 * Cache API of the data center that serves it: best effort, as each data
 * center keeps its own counts and the cache may drop an entry early.
 */
export async function allow(limits, ctx, window) {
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

/** Asks the ledger, the one place that counts and remembers without races. */
export async function ledger(env, op, args) {
  const stub = env.LEDGER.get(env.LEDGER.idFromName("ledger"));
  const r = await stub.fetch("https://ledger.invalid/", { method: "POST", body: JSON.stringify({ op, now: Date.now(), ...args }) });
  if (!r.ok) {
    throw new Error(`ledger ${op}: ${r.status}`);
  }
  return r.json();
}

export { randomId };
