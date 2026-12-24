// Stand-ins for what the worker runs on: GitHub, the Cache API, R2 and a
// Durable Object. Tests only.

import { createHash } from "node:crypto";
import { Ledger } from "../src/ledger.js";

export const BOT = "andruna-bot";
export const sha256 = (bytes) => createHash("sha256").update(bytes).digest("hex");

/** The MD5 of the parts' MD5s, as R2 names a file made of parts. */
export const composite = (parts) => createHash("md5").update(Buffer.concat(parts.map((p) => createHash("md5").update(p).digest()))).digest("hex");

/**
 * A Durable Object namespace: an object a name with a storage of its own,
 * values copied as the storage does. The ledger only waits for its storage,
 * which lets no other request in: one at a time. "reads" waits for GitHub
 * too, and meanwhile others come in. `data` is the ledger's storage.
 */
export function fakeLedger(env) {
  const objects = new Map();
  const get = (name) => {
    if (!objects.has(name)) {
      objects.set(name, fakeObject(env, name === "reads"));
    }
    return objects.get(name);
  };
  return { data: get("ledger").data, idFromName: (name) => name, get, stop: (name) => objects.get(name)?.stop() };
}

function fakeObject(env, open) {
  const data = new Map();
  const storage = {
    get: async (key) => structuredClone(data.get(key)),
    put: async (key, value) => void data.set(key, structuredClone(value)),
    delete: async (key) => data.delete(key),
    list: async ({ prefix = "" } = {}) => new Map([...data].filter(([k]) => k.startsWith(prefix)).sort(([a], [b]) => (a < b ? -1 : 1)).map(([k, v]) => [k, structuredClone(v)])),
  };
  let object = new Ledger({ storage }, env);
  let last = Promise.resolve();
  return {
    data,
    /** The runtime stops an idle object: what is in memory is gone. */
    stop: () => void (object = new Ledger({ storage }, env)),
    fetch: (url, init) => {
      if (open) {
        return object.fetch(new Request(url, init));
      }
      const run = last.then(() => object.fetch(new Request(url, init)));
      last = run.catch(() => {});
      return run;
    },
  };
}

/** An R2 bucket with multipart uploads; `now` can be moved. */
export function fakeBucket() {
  const objects = new Map();
  const uploads = new Map();
  let next = 0;
  const bucket = {
    objects,
    uploads,
    now: () => Date.now(),
    /** Set to make the next calls of a kind fail: "part", "complete", "put". */
    failing: new Set(),
    /** Changes the bytes of a part on their way, as a broken network would. */
    damage: (bytes) => bytes,
    completed: 0,
    async head(key) {
      const o = objects.get(key);
      return o ? { key, size: o.bytes.length, etag: o.etag, uploaded: new Date(o.at) } : null;
    },
    async put(key, value) {
      if (bucket.failing.has("put")) {
        throw new Error("put failed");
      }
      objects.set(key, { bytes: Buffer.from(value), at: bucket.now() });
    },
    async delete(keys) {
      for (const key of [keys].flat()) {
        objects.delete(key);
      }
    },
    async list({ cursor } = {}) {
      // Pages of 2, so that paging is really used.
      const all = [...objects].map(([key, o]) => ({ key, uploaded: new Date(o.at) })).filter((o) => !cursor || o.key > cursor).sort((a, b) => (a.key < b.key ? -1 : 1));
      const page = all.slice(0, 2);
      return { objects: page, truncated: all.length > 2, cursor: page.at(-1)?.key };
    },
    async createMultipartUpload(key) {
      const uploadId = `upload-${++next}`;
      uploads.set(uploadId, { key, parts: new Map() });
      return bucket.resumeMultipartUpload(key, uploadId);
    },
    resumeMultipartUpload(key, uploadId) {
      const known = () => {
        const u = uploads.get(uploadId);
        if (!u || u.key !== key) {
          throw new Error("NoSuchUpload");
        }
        return u;
      };
      return {
        key,
        uploadId,
        async uploadPart(partNumber, body) {
          const bytes = bucket.damage(Buffer.from(await new Response(body).arrayBuffer()), partNumber);
          if (bucket.failing.has("part")) {
            throw new Error("part failed");
          }
          // Opaque, as in the Workers runtime.
          const etag = `part-${sha256(bytes).slice(0, 12)}`;
          known().parts.set(partNumber, { bytes, etag });
          return { partNumber, etag };
        },
        async complete(parts) {
          const u = known();
          if (bucket.failing.has("complete")) {
            throw new Error("complete failed");
          }
          for (const p of parts) {
            if (u.parts.get(p.partNumber)?.etag !== p.etag) {
              throw new Error("InvalidPart");
            }
          }
          const sent = parts.map((p) => u.parts.get(p.partNumber).bytes);
          objects.set(key, { bytes: Buffer.concat(sent), at: bucket.now(), etag: `${composite(sent)}-${sent.length}` });
          uploads.delete(uploadId);
          bucket.completed++;
          return bucket.head(key);
        },
        async abort() {
          known();
          uploads.delete(uploadId);
        },
      };
    },
  };
  return bucket;
}

/** `works`: false for a cache that keeps nothing, as Cloudflare allows on workers.dev. */
export function fakeCache(works = true) {
  const cache = new Map();
  globalThis.caches = {
    default: {
      match: async (req) => (cache.has(req.url) ? new Response(cache.get(req.url)) : undefined),
      put: async (req, res) => void (works && cache.set(req.url, await res.text())),
      delete: async (req) => cache.delete(req.url),
    },
  };
  return cache;
}

/**
 * GitHub, as far as the worker asks it. `issues` and `comments` may be
 * filled by a test; `answer(method, path)` may return a response instead.
 */
export function fakeGithub() {
  const gh = { issues: new Map(), comments: new Map(), calls: [], searches: [], answer: () => undefined, next: 100 };
  const json = (status, v, headers) => new Response(JSON.stringify(v), { status, headers });
  gh.issue = (fields) => {
    const number = fields.number ?? ++gh.next;
    const issue = {
      number, title: `Issue ${number}`, body: "", state: "open", labels: [{ name: "from-app" }], comments: 0, locked: false, user: { login: BOT },
      author_association: "NONE", created_at: "2026-12-01T10:00:00Z", updated_at: "2026-12-01T10:00:00Z", html_url: `https://github.com/abaye123/andruna/issues/${number}`, ...fields,
    };
    gh.issues.set(number, issue);
    return issue;
  };
  gh.comment = (number, fields) => {
    const id = ++gh.next;
    const comment = {
      id, body: "", user: { login: BOT }, author_association: "NONE", created_at: new Date().toISOString(),
      issue_url: `https://api.github.com/repos/abaye123/andruna/issues/${number}`, ...fields,
    };
    gh.comments.set(id, comment);
    gh.issues.get(number).comments++;
    return comment;
  };
  const of = (number) => [...gh.comments.values()].filter((c) => c.issue_url.endsWith(`/issues/${number}`));
  globalThis.fetch = async (url, init = {}) => {
    const u = new URL(url);
    const method = init.method || "GET";
    const path = u.pathname.replace("/repos/abaye123/andruna", "");
    const body = init.body ? JSON.parse(init.body) : null;
    gh.calls.push(`${method} ${path}`);
    const instead = await gh.answer(method, path, body);
    if (instead) {
      return instead;
    }
    if (path === "/user") {
      return json(200, { login: BOT });
    }
    if (path.startsWith("/labels")) {
      return json(200, {});
    }
    if (path === "/search/issues") {
      gh.searches.push(u.searchParams.get("q"));
      const items = [...gh.issues.values()];
      const [size, page] = [Number(u.searchParams.get("per_page")), Number(u.searchParams.get("page"))];
      return json(200, { total_count: items.length, items: items.slice(size * (page - 1), size * page) });
    }
    if (path === "/issues" && method === "GET") {
      const [size, page] = [Number(u.searchParams.get("per_page")), Number(u.searchParams.get("page"))];
      return json(200, [...gh.issues.values()].slice(size * (page - 1), size * page));
    }
    if (path === "/issues") {
      return json(201, gh.issue({ ...body, labels: body.labels.map((name) => ({ name })) }));
    }
    if (path === "/issues/comments") {
      const [size, page] = [Number(u.searchParams.get("per_page")), Number(u.searchParams.get("page"))];
      return json(200, [...gh.comments.values()].reverse().slice(size * (page - 1), size * page));
    }
    const m = /^\/issues\/(comments\/)?(\d+)(\/comments)?$/.exec(path);
    const item = m && (m[1] ? gh.comments : gh.issues).get(Number(m[2]));
    if (!item) {
      return json(404, { message: "Not Found" });
    }
    if (m[3]) {
      if (method === "POST") {
        return json(201, gh.comment(Number(m[2]), body));
      }
      const [size, page] = [Number(u.searchParams.get("per_page")), Number(u.searchParams.get("page") ?? 1)];
      return json(200, of(Number(m[2])).slice(size * (page - 1), size * page));
    }
    if (method === "PATCH") {
      Object.assign(item, body);
    }
    return json(200, item);
  };
  gh.commentsOf = of;
  return gh;
}
