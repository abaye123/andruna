// The ledger (ADR 0266): a Durable Object that remembers what must not be
// raced: the state of uploads, how much was uploaded, what is limited, and
// which reports and replies were posted. The runtime lets no other request
// in while one waits for the storage, so each operation below happens as a
// whole. It talks to nobody. A second object of the same class, "reads",
// reads GitHub for everybody (src/reads.js).

import { FILES_TICKET_SECONDS, FILE_DAYS, MIB, REUSE_DAYS, contentName, fileKey, manifestKey, maxPuts } from "./files.js";
import { Reads } from "./reads.js";

const SECOND = 1000;
const HOUR = 3600 * SECOND;
const DAY = 24 * HOUR;
/** A request that did not come back is taken for lost after this long. */
const BUSY = 60 * SECOND;
/** How long the request id of a reply and the proof of a report are remembered. */
const KEPT = 7 * DAY;

/** Limits of replies: `[name, how many, for how long]`. One address cannot use up everybody's day. */
export const REPLY_LIMITS = (issue, address) => [
  [`reply/${address}/${issue}`, 6, HOUR],
  [`reply/${address}`, 30, HOUR],
  [`reply-day/${address}`, 60, DAY],
  [`reply-issue/${issue}`, 60, DAY],
  ["reply-all", 500, DAY],
];

/** Limits of tries, refused ones too, which are not given back: each asks GitHub. */
export const TRY_LIMITS = (address) => [
  [`reply-try/${address}`, 60, HOUR],
  ["reply-try-all", 500, HOUR],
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
    this.reads = new Reads(state.storage, env);
  }

  async fetch(request) {
    const { op, ...args } = await request.json();
    if (op === "read" || op === "forget") {
      return Response.json(await this.reads[op](args));
    }
    const operation = OPERATIONS[op];
    if (!operation) {
      return new Response("unknown operation", { status: 400 });
    }
    return Response.json((await operation(this.storage, args, this.env)) ?? {});
  }
}

const OPERATIONS = {
  /** Counts against every limit, or against none and says so. */
  async allow(storage, { now, limits, window }) {
    const counted = await count(storage, now, limits.map(({ key, limit }) => [key, limit, window * SECOND]));
    return counted ? { counted } : { error: "too_many" };
  },

  /** What was counted for nothing. */
  async refund(storage, { counted }) {
    await refund(storage, counted);
  },

  /**
   * A report with the hash of its sender's secret is about to be filed.
   * `go`: file it; `check`: an earlier try may have got through, look for it
   * from that time on; `done`: the answer it got. The hash stands in the
   * public issue, so the answer, with its upload tickets, is only for who
   * knows the request's id too.
   */
  async report(storage, { now, reporter, id, limits, window }) {
    const key = `filed/${reporter}`;
    const before = await storage.get(key);
    if (before && (!id || before.id !== id)) {
      return { error: "already_sent" };
    }
    const known = await turn(storage, key, now);
    if (known) {
      return known;
    }
    const counted = await count(storage, now, limits.map(({ key: name, limit }) => [name, limit, window * SECOND]));
    if (!counted) {
      return { error: "too_many" };
    }
    await storage.put(key, { id, since: now, at: now, result: null, counted });
    return { go: true };
  },

  /** `result`: filed; `refused`: surely not; neither: nobody knows, the next try has to look. */
  async reported(storage, { reporter, result = null, refused = false }) {
    await ended(storage, `filed/${reporter}`, result, refused);
  },

  /** Where files with this content are stored, by what was announced. */
  async known(storage, { now, files }) {
    const keys = [];
    for (const f of files) {
      const found = await storage.get(`stored/${contentName(f)}`);
      keys.push(found && now - found.at < REUSE_DAYS * DAY ? found.key : null);
    }
    return { keys };
  },

  /** A new upload: counted against the limits by what will really be sent. */
  async reserve(storage, { now, ticket, mark, files, address, issue, url, target }, env) {
    const limits = fileLimits(env);
    const bytes = files.reduce((sum, f) => sum + (f.shared ? 0 : f.size), 0);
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
      // `shared`: stored by another upload, whose object it stays.
      files: files.map((f, i) => ({ ...f, shared: Boolean(f.shared), key: f.shared ?? fileKey(mark, i), stored: Boolean(f.shared), upload: null, received: {} })),
      result: null,
      finishing: 0,
      turn: 0,
      puts: 0,
      told: false,
    });
    return {};
  },

  async ticket(storage, { now, ticket }) {
    return { ticket: await open(storage, ticket, now) };
  },

  /** A part is about to be stored: counted, as each costs. */
  async putting(storage, { now, ticket }) {
    const t = await open(storage, ticket, now);
    if (t && !t.result) {
      if (t.puts >= maxPuts(t.files.filter((f) => !f.shared))) {
        return { error: "too_many_parts" };
      }
      t.puts++;
      await storage.put(`ticket/${ticket}`, t);
    }
    return { ticket: t };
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

  /** Takes the right to finish: one request at a time, and the next one when that did not come back. */
  async finish(storage, { now, ticket }) {
    const t = await open(storage, ticket, now);
    if (t && !t.result) {
      if (now - t.finishing < BUSY) {
        return { busy: true };
      }
      t.finishing = now;
      t.turn++;
      await storage.put(`ticket/${ticket}`, t);
    }
    return { ticket: t };
  },

  /** The issue is about to say that the files are here: from now on they stay. */
  async telling(storage, { now, ticket }) {
    const t = await open(storage, ticket, now);
    if (!t) {
      return { gone: true };
    }
    if (!t.result) {
      t.told = true;
      await storage.put(`ticket/${ticket}`, t);
    }
    return { result: t.result };
  },

  /**
   * What finishing came to: files stored, files to send again, and the
   * answer once it is over. The first answer stays: a request that was taken
   * for lost and comes back late changes nothing any more. `gone`: the
   * upload was given up meanwhile.
   */
  async finished(storage, { now, ticket, turn: mine, told, stored = [], damaged = [], result = null }) {
    const t = await open(storage, ticket, now);
    if (!t) {
      return { gone: true };
    }
    if (t.result) {
      return { result: t.result };
    }
    for (const i of stored) {
      t.files[i].stored = true;
    }
    for (const { index, upload } of damaged) {
      if (!t.files[index].stored && t.files[index].upload === upload) {
        Object.assign(t.files[index], { upload: null, received: {} });
      }
    }
    if (result) {
      await release(storage, t, (f) => !f.stored);
      for (const f of t.files) {
        if (f.stored && !f.shared) {
          await storage.put(`stored/${contentName(f)}`, { key: f.key, at: now });
        }
      }
      t.result = result;
    }
    if (mine === t.turn) {
      t.finishing = 0;
      t.told = told;
    }
    await storage.put(`ticket/${ticket}`, t);
    return { result };
  },

  /**
   * The user stopped. What was stored is for the caller to delete; until it
   * says `discarded` the room stays taken.
   */
  async cancel(storage, { now, ticket }) {
    const t = await open(storage, ticket, now);
    if (!t || t.result || t.told || now - t.finishing < BUSY) {
      return { discard: null };
    }
    await storage.put(`ticket/${ticket}`, { ...t, closing: true });
    return { discard: remains(ticket, t) };
  },

  /** Nothing of the upload is stored any more. */
  async discarded(storage, { ticket }) {
    const t = await storage.get(`ticket/${ticket}`);
    if (t?.closing) {
      await release(storage, t, () => true);
      await storage.delete(`ticket/${ticket}`);
    }
  },

  /**
   * A reply is about to be posted. `go`: post it; `check`: an earlier try
   * may have got through, look for it from that time on; `done`: its answer.
   */
  async reply(storage, { now, issue, id, hash, address }) {
    const key = `replied/${issue}/${id}`;
    const before = await storage.get(key);
    if (before && before.hash !== hash) {
      return { error: "request_id_used" };
    }
    const known = await turn(storage, key, now);
    if (known) {
      return known;
    }
    if (!(await count(storage, now, TRY_LIMITS(address)))) {
      return { error: "too_many" };
    }
    const counted = await count(storage, now, REPLY_LIMITS(issue, address));
    if (!counted) {
      return { error: "too_many" };
    }
    await storage.put(key, { hash, since: now, at: now, result: null, counted });
    return { go: true };
  },

  /** As `reported`. */
  async replied(storage, { issue, id, result = null, refused = false }) {
    await ended(storage, `replied/${issue}/${id}`, result, refused);
  },

  /** Daily: forgets what is over; what unfinished uploads left is for the caller to delete. */
  async sweep(storage, { now }) {
    const discard = [];
    for (const [key, t] of await storage.list({ prefix: "ticket/" })) {
      if (t.expires > now && !t.closing) {
        continue;
      }
      if (t.result) {
        await storage.delete(key);
      } else if (t.told) {
        // The issue may name these files: they stay their 30 days.
        await release(storage, t, (f) => !f.stored);
        await storage.delete(key);
      } else {
        await storage.put(key, { ...t, closing: true });
        discard.push(remains(key.slice("ticket/".length), t));
      }
    }
    for (const [key, c] of await storage.list({ prefix: "count/" })) {
      if (c.until <= now) {
        await storage.delete(key);
      }
    }
    for (const prefix of ["replied/", "filed/"]) {
      for (const [key, e] of await storage.list({ prefix })) {
        if (e.since + KEPT <= now) {
          await storage.delete(key);
        }
      }
    }
    for (const [key, s] of await storage.list({ prefix: "stored/" })) {
      if (s.at + REUSE_DAYS * DAY <= now) {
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
    return { discard };
  },
};

/** Counts `[name, limit, window]` each once more, or nothing (null) when one is reached. What it gives is for `refund`. */
async function count(storage, now, limits) {
  const counts = [];
  for (const [name, limit, window] of limits) {
    const c = await storage.get(`count/${name}`);
    const current = c && c.until > now ? c : { n: 0, until: now + window };
    if (current.n >= limit) {
      return null;
    }
    counts.push([name, { n: current.n + 1, until: current.until }]);
  }
  for (const [name, c] of counts) {
    await storage.put(`count/${name}`, c);
  }
  return counts.map(([name, { until }]) => [name, until]);
}

async function refund(storage, counted) {
  for (const [name, until] of counted ?? []) {
    const c = await storage.get(`count/${name}`);
    // Not from a later window.
    if (c && c.until === until && c.n > 0) {
      await storage.put(`count/${name}`, { ...c, n: c.n - 1 });
    }
  }
}

/** What to do with a request that was here before; null for a new one. */
async function turn(storage, key, now) {
  const known = await storage.get(key);
  if (!known) {
    return null;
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

async function ended(storage, key, result, refused) {
  const known = await storage.get(key);
  // An answer stays, whatever a late try says.
  if (!known || known.result) {
    return;
  }
  if (refused) {
    await refund(storage, known.counted);
    await storage.delete(key);
  } else {
    await storage.put(key, { ...known, at: 0, result });
  }
}

async function open(storage, ticket, now) {
  const t = await storage.get(`ticket/${ticket}`);
  return t && !t.closing && t.expires > now ? t : null;
}

/** All that an upload may have put into the bucket. */
function remains(ticket, t) {
  const own = t.files.filter((f) => !f.shared);
  return {
    ticket,
    uploads: own.filter((f) => f.upload && !f.stored).map(({ key, upload }) => ({ key, upload })),
    keys: [...own.map((f) => f.key), manifestKey(t.issue, t.target)],
  };
}

/** Files of this upload that take no room after all; the address's own count stays. */
async function release(storage, t, isFree) {
  const counted = await storage.get(`day/${t.day}`);
  const unused = t.files.reduce((sum, f) => sum + (!f.shared && isFree(f) ? f.size : 0), 0);
  if (counted && unused > 0) {
    await storage.put(`day/${t.day}`, { ...counted, bytes: Math.max(0, counted.bytes - unused) });
  }
}
