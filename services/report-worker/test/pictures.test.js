import { test, beforeEach } from "node:test";
import assert from "node:assert/strict";
import { deflateSync } from "node:zlib";
import { MAX_PICTURE_BYTES, announcedPictures, inspectPicture, parsePicturePath } from "../src/pictures.js";
import { MAX_ISSUE_BODY, MAX_LOG } from "../src/report.js";
import worker from "../src/worker.js";

function chunk(name, data = Buffer.alloc(0)) {
  const head = Buffer.alloc(8);
  head.writeUInt32BE(data.length);
  head.write(name, 4, "latin1");
  // The worker does not check the CRC.
  return Buffer.concat([head, data, Buffer.alloc(4)]);
}

function png({ width = 2, height = 2, extra = [], tail = Buffer.alloc(0), pixels = deflateSync(Buffer.alloc(14)) } = {}) {
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr.set([8, 2], 8);
  const signature = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  return Buffer.concat([signature, chunk("IHDR", ihdr), ...extra, chunk("IDAT", pixels), chunk("IEND"), tail]);
}

function segment(mark, data) {
  const head = Buffer.from([0xff, mark, 0, 0]);
  head.writeUInt16BE(data.length + 2, 2);
  return Buffer.concat([head, Buffer.from(data)]);
}

function jpeg({ width = 3, height = 5, extra = [], tail = Buffer.alloc(0) } = {}) {
  const frame = [8, height >> 8, height & 255, width >> 8, width & 255, 1, 1, 0x11, 0];
  return Buffer.concat([
    Buffer.from([0xff, 0xd8]),
    segment(0xe0, Buffer.from("JFIF\0\x01\x01\0\0\x01\0\x01\0\0", "latin1")),
    ...extra,
    // A table that holds the end marker's bytes must not end the picture.
    segment(0xdb, [0, 0xff, 0xd9]),
    segment(0xc0, frame),
    segment(0xda, [1, 1, 0, 0, 63, 0]),
    // Stuffed byte and restart marker inside the data.
    Buffer.from([0x12, 0xff, 0x00, 0x34, 0xff, 0xd0, 0x56]),
    segment(0xda, [1, 1, 0, 0, 63, 0]),
    Buffer.from([0x78, 0xff, 0xd9]),
    tail,
  ]);
}

test("a real PNG or JPEG is accepted with its size", () => {
  assert.deepEqual(inspectPicture(png()), { ok: true, type: "png", width: 2, height: 2 });
  assert.deepEqual(inspectPicture(jpeg()), { ok: true, type: "jpg", width: 3, height: 5 });
});

test("anything else, metadata and trailing data are refused", () => {
  const bad = {
    empty: Buffer.alloc(0),
    html: Buffer.from("<html><script>1</script>"),
    gif: Buffer.from("GIF89a"),
    "png signature only": png().subarray(0, 8),
    "png cut": png().subarray(0, 50),
    "png with text": png({ extra: [chunk("tEXt", Buffer.from("Author\0name"))] }),
    "png with exif": png({ extra: [chunk("eXIf", Buffer.from("x"))] }),
    "png with data after it": png({ tail: Buffer.from("<html>") }),
    "jpeg cut": jpeg().subarray(0, 40),
    "jpeg with exif": jpeg({ extra: [segment(0xe1, Buffer.from("Exif\0\0"))] }),
    "jpeg with a comment": jpeg({ extra: [segment(0xfe, Buffer.from("hello"))] }),
    "jpeg with data after it": jpeg({ tail: Buffer.from("PK") }),
  };
  for (const [name, bytes] of Object.entries(bad)) {
    assert.deepEqual(inspectPicture(bytes), { ok: false, error: "invalid_picture" }, name);
  }
});

test("dimensions and bytes are bounded", () => {
  assert.equal(inspectPicture(png({ width: 4096, height: 1 })).ok, true);
  for (const size of [{ width: 0 }, { height: 0 }, { width: 4097 }, { height: 0xffffffff }]) {
    assert.equal(inspectPicture(png(size)).error, "invalid_picture_size", JSON.stringify(size));
  }
  assert.equal(inspectPicture(png({ pixels: Buffer.alloc(MAX_PICTURE_BYTES) })).error, "picture_too_large");
});

test("announced pictures and picture paths", () => {
  assert.deepEqual([{}, { pictures: null }, { pictures: 0 }, { pictures: 4 }].map(announcedPictures), [0, 0, 0, 4]);
  for (const pictures of [-1, 5, 1.5, "1", [], true]) {
    assert.equal(announcedPictures({ pictures }), null, String(pictures));
  }
  const id = "0a".repeat(16);
  assert.deepEqual(parsePicturePath(`/picture/${id}.png`), { id, type: "png" });
  for (const path of [`/picture/${id}`, `/picture/${id}.svg`, `/picture/${id}.png/x`, "/picture/../x.png", `/picture/${id.toUpperCase()}.png`]) {
    assert.equal(parsePicturePath(path), null, path);
  }
});

// The request handler, with GitHub, the Cache API and KV replaced by fakes.

let texts;
let calls;
let store;
let failPatch;
let failPut;
let env;

beforeEach(() => {
  texts = new Map();
  calls = [];
  store = new Map();
  failPatch = false;
  failPut = () => false;
  env = {
    GITHUB_TOKEN: "t",
    REPORT_KEY: "k",
    REPORT_PICTURES: {
      async get(key) {
        return store.has(key) ? JSON.parse(store.get(key).value) : null;
      },
      async getWithMetadata(key) {
        const v = store.get(key);
        return v ? { value: new Uint8Array(v.value).buffer, metadata: v.metadata } : { value: null, metadata: null };
      },
      async put(key, value, options) {
        if (failPut(key)) {
          throw new Error("KV PUT failed: 429");
        }
        store.set(key, { value, ...options });
      },
      async delete(key) {
        store.delete(key);
      },
    },
  };
  const cache = new Map();
  globalThis.caches = {
    default: {
      match: async (req) => (cache.has(req.url) ? new Response(cache.get(req.url)) : undefined),
      put: async (req, res) => void cache.set(req.url, await res.text()),
    },
  };
  globalThis.fetch = async (url, init = {}) => {
    const u = new URL(url);
    const path = u.pathname.replace("/repos/abaye123/andruna", "");
    const method = init.method || "GET";
    calls.push(`${method} ${path}`);
    const json = (status, v) => new Response(JSON.stringify(v), { status });
    const number = (p) => Number(p.split("/").pop());
    if (path.startsWith("/labels")) {
      return json(200, {});
    }
    if (method === "GET" && path === "/issues") {
      const open = [...texts].filter(([p]) => /^\/issues\/\d+$/.test(p));
      return json(200, open.map(([p, body]) => ({ number: number(p), html_url: `https://github.com/i/${number(p)}`, body })));
    }
    if (method === "POST") {
      const n = 100 + texts.size;
      texts.set(path === "/issues" ? `/issues/${n}` : `/issues/comments/${n}`, JSON.parse(init.body).body);
      return json(201, { id: n, number: n, html_url: `https://github.com/i/${n}` });
    }
    if (!texts.has(path)) {
      return json(404, {});
    }
    if (method === "PATCH") {
      if (failPatch === "lost before") {
        throw new Error("network");
      }
      if (failPatch === true) {
        return json(500, {});
      }
      texts.set(path, JSON.parse(init.body).body);
      if (failPatch === "lost after") {
        throw new Error("network");
      }
    }
    return json(200, { body: texts.get(path) });
  };
});

const problem = {
  kind: "problem",
  reason: "app",
  package: "com.example.notes",
  andruna_version: "0.1.0",
  windows_version: "10.0.26100.0",
  architecture: "X64",
  language: "he",
  description: "The list is drawn twice",
  crash: "",
  log: "",
};
const HEADERS = { "X-Report-Key": "k", "CF-Connecting-IP": "203.0.113.9" };

async function post(path, body, headers = HEADERS) {
  const r = await worker.fetch(new Request(`https://worker.invalid${path}`, { method: "POST", headers, body }), env, {});
  return { status: r.status, json: await r.json() };
}

const report = (extra = {}) => post("/report", JSON.stringify({ ...problem, ...extra }));

function upload(ticket, files, headers) {
  const form = new FormData();
  for (const f of files) {
    form.append("picture", new Blob([f]), "p");
  }
  return post(`/pictures?ticket=${ticket}`, form, headers);
}

const stored = () => [...store.keys()].filter((k) => k.startsWith("picture:"));
const load = (path, method = "GET") => worker.fetch(new Request(`https://worker.invalid${path}`, { method }), env, {});

test("an app that announces no pictures gets the answer it always got", async () => {
  const r = await report();
  assert.equal(r.status, 201);
  assert.deepEqual(Object.keys(r.json), ["ok", "issue", "url", "duplicate", "error"]);
  assert.equal(store.size, 0);
});

for (const count of [1, 4]) {
  test(`${count} pictures are stored, shown in the issue and served`, async () => {
    const filed = await report({ pictures: count });
    assert.equal(stored().length, 0, "nothing is stored before the upload");
    const files = Array.from({ length: count }, (_, i) => (i % 2 ? jpeg() : png()));
    const r = await upload(filed.json.pictures.upload, files);
    assert.equal(r.status, 200, JSON.stringify(r.json));
    assert.equal(r.json.issue, filed.json.issue);
    const text = texts.get(`/issues/${filed.json.issue}`);
    const paths = [...text.matchAll(/!\[Picture \d\]\(https:\/\/worker\.invalid(\/picture\/[^)]+)\)/g)].map((m) => m[1]);
    assert.equal(paths.length, count);
    assert.equal(new Set(paths).size, count);
    for (const [i, path] of paths.entries()) {
      const p = await load(path);
      assert.equal(p.status, 200);
      assert.equal(p.headers.get("Content-Type"), i % 2 ? "image/jpeg" : "image/png");
      assert.equal(p.headers.get("X-Content-Type-Options"), "nosniff");
      assert.equal(p.headers.get("Content-Security-Policy"), "default-src 'none'; sandbox");
      assert.deepEqual(Buffer.from(await p.arrayBuffer()), files[i]);
    }
    assert.ok([...store.values()].every((v) => v.expirationTtl >= 60), "everything stored expires");
  });
}

test("the same upload twice shows and stores the pictures once", async () => {
  const filed = await report({ pictures: 2 });
  const first = await upload(filed.json.pictures.upload, [png(), png()]);
  const text = texts.get(`/issues/${filed.json.issue}`);
  const again = await upload(filed.json.pictures.upload, [png(), png()]);
  assert.deepEqual(again, first);
  assert.equal(texts.get(`/issues/${filed.json.issue}`), text);
  assert.equal(stored().length, 2);
});

test("pictures of a repeated crash go to its comment, two reports stay apart", async () => {
  const crash = { kind: "crash", reason: "exception", crash: "java.lang.IllegalStateException: x", pictures: 1 };
  const one = await report(crash);
  HEADERS["CF-Connecting-IP"] = "203.0.113.10";
  const two = await report(crash);
  HEADERS["CF-Connecting-IP"] = "203.0.113.9";
  assert.equal(two.json.duplicate, true);
  await upload(two.json.pictures.upload, [png()]);
  const [issue, comment] = [...texts.values()];
  assert.ok(!issue.includes("### Pictures"));
  assert.ok(comment.includes("### Pictures"));
  await upload(one.json.pictures.upload, [png()]);
  assert.ok(texts.get(`/issues/${one.json.issue}`).includes("### Pictures"));
});

test("without the namespace, or when it fails, the report is filed and the answer says so", async () => {
  failPut = () => true;
  const failed = await report({ pictures: 1 });
  assert.equal(failed.status, 201);
  assert.deepEqual(failed.json.pictures, { upload: null, error: "storage_failed" });
  delete env.REPORT_PICTURES;
  const none = await report({ pictures: 1 });
  assert.equal(none.status, 201);
  assert.deepEqual(none.json.pictures, { upload: null, error: "not_configured" });
  assert.equal((await upload("0a".repeat(16), [png()])).status, 503);
  assert.equal((await load(`/picture/${"0a".repeat(16)}.png`)).status, 404);
});

test("nothing stays stored when a picture or the issue fails", async () => {
  const filed = await report({ pictures: 2 });
  const ticket = filed.json.pictures.upload;
  assert.equal((await upload(ticket, [png(), Buffer.from("<html>")])).json.error, "invalid_picture");
  let puts = 0;
  failPut = () => ++puts === 2;
  assert.equal((await upload(ticket, [png(), png()])).json.error, "storage_failed");
  failPut = () => false;
  failPatch = true;
  assert.equal((await upload(ticket, [png(), png()])).json.error, "github_error");
  assert.equal(stored().length, 0);
  failPatch = false;
  assert.equal((await upload(ticket, [png(), png()])).status, 200, "the ticket still works afterwards");
});

test("no answer from GitHub: the pictures stay only when the issue shows them", async () => {
  const filed = await report({ pictures: 1 });
  const ticket = filed.json.pictures.upload;
  failPatch = "lost before";
  assert.equal((await upload(ticket, [png()])).json.error, "github_error");
  assert.equal(stored().length, 0);
  failPatch = "lost after";
  assert.equal((await upload(ticket, [png()])).status, 200);
  assert.equal(stored().length, 1);
});

test("an upload needs the key, a known ticket and the announced count", async () => {
  const filed = await report({ pictures: 1 });
  const ticket = filed.json.pictures.upload;
  assert.equal((await upload(ticket, [png()], { "X-Report-Key": "no" })).status, 401);
  assert.equal((await upload("nonsense", [png()])).json.error, "invalid_ticket");
  assert.equal((await upload("0a".repeat(16), [png()])).json.error, "unknown_ticket");
  assert.equal((await upload(ticket, [])).json.error, "invalid_pictures");
  assert.equal((await upload(ticket, [png(), png()])).json.error, "invalid_pictures");
  assert.equal((await post(`/pictures?ticket=${ticket}`, "text")).json.error, "bad_form");
  assert.equal((await post(`/pictures?ticket=${ticket}`, Buffer.alloc(4 * MAX_PICTURE_BYTES + 20000))).status, 413);
  assert.equal(stored().length, 0);
});

test("uploads are limited per address", async () => {
  const statuses = [];
  for (let i = 0; i < 11; i++) {
    statuses.push((await upload("0a".repeat(16), [png()])).status);
  }
  assert.deepEqual(statuses, [...Array(10).fill(404), 429]);
});

test("too many pictures are refused before anything is filed", async () => {
  const r = await report({ pictures: 5 });
  assert.deepEqual([r.status, r.json.error, texts.size], [400, "invalid_pictures", 0]);
});

test("a full log still leaves room for the pictures", async () => {
  const filed = await report({ pictures: 4, log: "@ line\n".repeat(MAX_LOG / 7), description: "<".repeat(2000) });
  await upload(filed.json.pictures.upload, [png(), png(), png(), png()]);
  const text = texts.get(`/issues/${filed.json.issue}`);
  assert.ok(text.includes("Picture 4"));
  assert.ok(text.length <= MAX_ISSUE_BODY, String(text.length));
});

test("a deleted picture is gone, and only reading is allowed", async () => {
  const filed = await report({ pictures: 1 });
  await upload(filed.json.pictures.upload, [png()]);
  const [key] = stored();
  const path = `/picture/${key.slice("picture:".length)}.png`;
  assert.equal((await load(path, "HEAD")).status, 200);
  assert.equal((await load(path, "DELETE")).status, 405);
  assert.equal((await load(path.replace("png", "jpg"))).status, 404, "only under its own type");
  store.delete(key);
  assert.equal((await load(path)).status, 404);
});
