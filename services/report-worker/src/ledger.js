// The ledger (ADR 0266): one Durable Object that remembers what must not be
// raced: the state of uploads, how much was uploaded, and which replies were
// posted. The runtime lets no other request in while one waits for the
// storage, so each operation below happens as a whole. It talks to nobody.

import { FILES_TICKET_SECONDS, FILE_DAYS, MIB } from "./files.js";

const SECOND = 1000;
const HOUR = 3600 * SECOND;
const DAY = 24 * HOUR;
/** A request that did not come back is taken for lost after this long. */
const BUSY = 60 * SECOND;
/** How long a reply's request id is remembered. */
const REPLY_KEPT = 7 * DAY;

/** Limits of replies: `[name, how many, for how long]`. */
export const REPLY_LIMITS = (issue, address) => [
  [`reply/${address}/${issue}`, 6, HOUR],
  [`reply/${address}`, 30, HOUR],
  [`reply-issue/${issue}`, 60, DAY],
  ["reply-all", 500, DAY],
];

const day = (now) => new Date(now).toISOString().slice(0, 10);

/** The upload limits, in bytes; the maintainer sets them in wrangler.toml. */
export function fileLimits(env) {
  const mb = (value, fallback) => (Number(value) > 0 ? Number(value) : fallback) * MIB;
  return {
    address: mb(env.FILES_DAY_ADDRESS_MB, 1000),
    day: mb(env.FILES_DAY_TOTAL_MB, 3000),
    // The size R2 stores for free.
    stored: mb(env.FILES_STORED_MB, 9500),
  };
}

export class Ledger {
  constructor(state, env) {
    this.storage = state.storage;
    this.env = env;
  }

  async fetch(request) {
    const { op, ...args } = await request.json();
    const operation = OPERATIONS[op];
    if (!operation) {
      return new Response("unknown operation", { status: 400 });
    }
    return Response.json((await operation(this.storage, args, this.env)) ?? {});
  }
}

const OPERATIONS = {
  /** A new upload: counted against the limits by what will really be sent. */
  async reserve(storage, { now, ticket, mark, files, address, issue, url, target }, env) {
    const limits = fileLimits(env);
    const bytes = files.reduce((sum, f) => sum + (f.stored ? 0 : f.size), 0);
    const today = day(now);
    const days = await storage.list({ prefix: "day/" });
    const counted = days.get(`day/${today}`) ?? { bytes: 0, addresses: {} };
    if (counted.bytes + bytes > limits.day || (counted.addresses[address] ?? 0) + bytes > limits.address) {
      return { error: "too_many" };
    }
    const oldest = `day/${day(now - FILE_DAYS * DAY)}`;
    let stored = 0;
    for (const [key, value] of days) {
      stored += key >= oldest ? value.bytes : 0;
    }
    if (stored + bytes > limits.stored) {
      return { error: "storage_full" };
    }
    counted.bytes += bytes;
    counted.addresses[address] = (counted.addresses[address] ?? 0) + bytes;
    await storage.put(`day/${today}`, counted);
    await storage.put(`ticket/${ticket}`, {
      issue,
      url,
      target,
      mark,
      day: today,
      expires: now + FILES_TICKET_SECONDS * SECOND,
      files: files.map((f) => ({ ...f, upload: null, received: {} })),
      result: null,
      finishing: 0,
    });
    return {};
  },

  async ticket(storage, { now, ticket }) {
    return { ticket: await open(storage, ticket, now) };
  },

  /** The multipart upload of a file: the first one named stays, whoever comes later gets that one. */
  async upload(storage, { now, ticket, index, upload }) {
    const t = await open(storage, ticket, now);
    if (!t || t.result) {
      return { upload: null };
    }
    if (!t.files[index].upload) {
      t.files[index].upload = upload;
      await storage.put(`ticket/${ticket}`, t);
    }
    return { upload: t.files[index].upload };
  },

  async part(storage, { now, ticket, index, part, upload, etag }) {
    const t = await open(storage, ticket, now);
    if (!t || t.result || t.files[index].upload !== upload) {
      return { kept: false };
    }
    t.files[index].received[part] = etag;
    await storage.put(`ticket/${ticket}`, t);
    return { kept: true };
  },

  /** Takes the right to finish: one request at a time. */
  async finish(storage, { now, ticket }) {
    const t = await open(storage, ticket, now);
    if (t && !t.result) {
      if (now - t.finishing < BUSY) {
        return { busy: true };
      }
      t.finishing = now;
      await storage.put(`ticket/${ticket}`, t);
    }
    return { ticket: t };
  },

  /** What finishing came to: files stored, files to send again, and the answer once it is over. */
  async finished(storage, { now, ticket, stored = [], damaged = [], result = null }) {
    const t = await open(storage, ticket, now);
    if (!t) {
      return {};
    }
    for (const i of stored) {
      t.files[i].stored = true;
    }
    for (const i of damaged) {
      Object.assign(t.files[i], { upload: null, received: {} });
    }
    if (result) {
      await release(storage, t);
    }
    t.result = result;
    t.finishing = 0;
    await storage.put(`ticket/${ticket}`, t);
    return {};
  },

  /** The user stopped, or nobody came back: the uploads to abort. */
  async cancel(storage, { now, ticket }) {
    const t = await open(storage, ticket, now);
    if (!t || t.result || now - t.finishing < BUSY) {
      return { uploads: [], cancelled: false };
    }
    await release(storage, t);
    await storage.delete(`ticket/${ticket}`);
    return { uploads: uploads(t), cancelled: true };
  },

  /**
   * A reply is about to be posted. `go`: post it; `check`: an earlier try
   * may have got through, look for it from that time on; `done`: its answer.
   */
  async reply(storage, { now, issue, id, hash, address }) {
    const key = `replied/${issue}/${id}`;
    const known = await storage.get(key);
    if (known) {
      if (known.hash !== hash) {
        return { error: "request_id_used" };
      }
      if (known.result) {
        return { done: known.result };
      }
      if (now - known.at < BUSY) {
        return { busy: true };
      }
      await storage.put(key, { ...known, at: now });
      return { check: known.since };
    }
    const counts = [];
    for (const [name, limit, window] of REPLY_LIMITS(issue, address)) {
      const c = await storage.get(`count/${name}`);
      const count = c && c.until > now ? c : { n: 0, until: now + window };
      if (count.n >= limit) {
        return { error: "too_many" };
      }
      counts.push([name, { n: count.n + 1, until: count.until }]);
    }
    for (const [name, count] of counts) {
      await storage.put(`count/${name}`, count);
    }
    await storage.put(key, { hash, since: now, at: now, result: null });
    return { go: true };
  },

  /** `result`: posted; `refused`: surely not posted; neither: nobody knows, the next try has to look. */
  async replied(storage, { issue, id, result = null, refused = false }) {
    const key = `replied/${issue}/${id}`;
    const known = await storage.get(key);
    if (!known) {
      return {};
    }
    if (refused) {
      await storage.delete(key);
    } else {
      await storage.put(key, { ...known, at: 0, result });
    }
    return {};
  },

  /** Daily: forgets what is over; the uploads nobody finished are for the caller to abort. */
  async sweep(storage, { now }) {
    const abandoned = [];
    for (const [key, t] of await storage.list({ prefix: "ticket/" })) {
      if (t.expires <= now) {
        if (!t.result) {
          await release(storage, t);
          abandoned.push(...uploads(t));
        }
        await storage.delete(key);
      }
    }
    for (const [key, count] of await storage.list({ prefix: "count/" })) {
      if (count.until <= now) {
        await storage.delete(key);
      }
    }
    for (const [key, reply] of await storage.list({ prefix: "replied/" })) {
      if (reply.since + REPLY_KEPT <= now) {
        await storage.delete(key);
      }
    }
    for (const [key, counted] of await storage.list({ prefix: "day/" })) {
      if (key < `day/${day(now - FILE_DAYS * DAY)}`) {
        await storage.delete(key);
      } else if (key !== `day/${day(now)}` && Object.keys(counted.addresses).length > 0) {
        await storage.put(key, { bytes: counted.bytes, addresses: {} });
      }
    }
    return { uploads: abandoned };
  },
};

async function open(storage, ticket, now) {
  const t = await storage.get(`ticket/${ticket}`);
  return t && t.expires > now ? t : null;
}

function uploads(t) {
  return t.files.filter((f) => f.upload && !f.stored).map((f) => ({ key: f.key, upload: f.upload }));
}

/** What was reserved and is not stored after all takes no room; the address's own count stays. */
async function release(storage, t) {
  const counted = await storage.get(`day/${t.day}`);
  const unused = t.files.reduce((sum, f) => sum + (f.stored ? 0 : f.size), 0);
  if (counted && unused > 0) {
    await storage.put(`day/${t.day}`, { ...counted, bytes: Math.max(0, counted.bytes - unused) });
  }
}
