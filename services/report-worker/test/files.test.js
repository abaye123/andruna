import { test, beforeEach } from "node:test";
import assert from "node:assert/strict";
import { MAX_FILES, MAX_FILES_BYTES, MIB, PART_BYTES, announcedFiles, filesRoom, filesText, partCount, partSize } from "../src/files.js";
import { MAX_ISSUE_BODY, MAX_LOG } from "../src/report.js";
import worker from "../src/worker.js";
import { fakeBucket, fakeCache, fakeGithub, fakeLedger, composite, sha256 } from "../testing/fakes.js";

const DAY = 24 * 3600 * 1000;
let gh;
let bucket;
let env;
let ip;

beforeEach(() => {
  fakeCache();
  gh = fakeGithub();
  bucket = fakeBucket();
  env = { GITHUB_TOKEN: "t", REPORT_KEY: "k", REPORT_FILES: bucket };
  env.LEDGER = fakeLedger(env);
  ip = "203.0.113.9";
});

const problem = {
  kind: "problem", reason: "app", package: "com.example.notes", andruna_version: "0.1.0", windows_version: "10.0.26100.0",
  architecture: "X64", language: "he", description: "The list is drawn twice", crash: "", log: "",
};

/** A file of `size` bytes that differs by `seed`. */
function apk(name, size, seed = 1) {
  const bytes = Buffer.alloc(size, seed);
  const parts = Array.from({ length: partCount(size) }, (_, i) => bytes.subarray(i * PART_BYTES, (i + 1) * PART_BYTES));
  return { bytes, parts, told: { name, size, sha256: sha256(bytes), md5: composite(parts) } };
}

async function call(method, path, body, headers = {}) {
  const init = { method, body, headers: { "X-Report-Key": "k", "CF-Connecting-IP": ip, ...headers } };
  if (Buffer.isBuffer(body)) {
    init.headers["Content-Length"] ??= String(body.length);
  }
  const r = await worker.fetch(new Request(`https://worker.invalid${path}`, init), env, {});
  return { status: r.status, json: await r.json() };
}

const report = (files, extra = {}) => call("POST", "/report", JSON.stringify({ ...problem, ...extra, installation_files: files?.map((f) => f.told ?? f) }));
const put = (ticket, i, n, bytes, headers) => call("PUT", `/files/${i}/${n}?ticket=${ticket}`, bytes, headers);
const finish = (ticket, more = "") => call("POST", `/files/finish?ticket=${ticket}${more}`);
const state = (ticket) => call("GET", `/files?ticket=${ticket}`);
async function sendAll(ticket, files) {
  for (const [i, f] of files.entries()) {
    for (const [p, bytes] of f.parts.entries()) {
      assert.equal((await put(ticket, i, p + 1, bytes)).status, 200);
    }
  }
}
const kept = () => [...bucket.objects.keys()].filter((k) => k.startsWith("files/"));
const textOf = (r) => gh.issues.get(r.json.issue).body;

test("parts: how many, how large", () => {
  assert.deepEqual([1, PART_BYTES, PART_BYTES + 1].map(partCount), [1, 1, 2]);
  assert.deepEqual([partSize(PART_BYTES + 3, 1), partSize(PART_BYTES + 3, 2), partSize(PART_BYTES + 3, 3), partSize(5, 0)], [PART_BYTES, 3, 0, 0]);
});

test("announced files: absent, empty, and everything malformed", () => {
  const f = apk("base.apk", 10).told;
  const read = (installation_files, extra = {}) => announcedFiles({ ...problem, ...extra, installation_files });
  assert.deepEqual([read(undefined), read(null), read([])], [[], [], []]);
  assert.equal(read([f]).length, 1);
  assert.equal(read(Array.from({ length: MAX_FILES }, (_, i) => ({ ...f, name: `s${i}.apk` }))).length, MAX_FILES);
  const bad = [
    "x", [null], [{ ...f, name: "../base.apk" }], [{ ...f, name: "base.exe" }], [{ ...f, name: "a|b.apk" }], [{ ...f, size: 0 }], [{ ...f, size: 1.5 }], [{ ...f, size: "10" }],
    [{ ...f, sha256: "ab" }], [{ ...f, md5: "ab" }], [{ ...f, md5: undefined }], [f, f], Array.from({ length: MAX_FILES + 1 }, (_, i) => ({ ...f, name: `s${i}.apk` })),
  ];
  for (const list of bad) {
    assert.equal(read(list), null, JSON.stringify(list)?.slice(0, 80));
  }
  assert.equal(read([f], { package: "" }), null);
  assert.equal(read([f], { kind: "suggestion" }), null);
});

test("a report without files gets the answer it always got", async () => {
  const r = await report(undefined);
  assert.deepEqual(Object.keys(r.json), ["ok", "issue", "url", "duplicate", "error"]);
  assert.ok([...env.LEDGER.data.keys()].every((k) => k.startsWith("count/")));
});

for (const count of [1, 5]) {
  test(`${count} files are kept, and the public issue names them and gives no way to them`, async () => {
    const files = Array.from({ length: count }, (_, i) => apk(i ? `split_${i}.apk` : "base.apk", i === 0 ? 2 * PART_BYTES + 7 : 100 + i, i + 1));
    const filed = await report(files);
    assert.equal(filed.status, 201);
    assert.equal(kept().length, 0, "the report is filed before any file");
    const ticket = filed.json.files.upload;
    await sendAll(ticket, files);
    assert.ok(!textOf(filed).includes("Installation files"), "nothing is said before all are here");
    const r = await finish(ticket);
    assert.deepEqual([r.status, r.json.files, r.json.issue], [200, files.map(() => true), filed.json.issue]);
    const text = textOf(filed);
    for (const f of files) {
      assert.ok(text.includes(`| \`${f.told.name}\` | `) && text.includes(f.told.sha256));
    }
    assert.ok(!text.includes(ticket) && !/https?:|files\//.test(text.slice(text.indexOf("### Installation files"))));

    // The developer's list leads to the very bytes.
    const list = JSON.parse(bucket.objects.get(`issue/${filed.json.issue}/report.json`).bytes);
    assert.deepEqual(list.files.map((f) => sha256(bucket.objects.get(f.key).bytes)), files.map((f) => f.told.sha256));
    assert.equal(bucket.uploads.size, 0);
  });
}

test("a part sent twice, a finish sent twice, and two at once change nothing", async () => {
  const f = apk("base.apk", PART_BYTES + 5);
  const filed = await report([f]);
  const ticket = filed.json.files.upload;
  const both = await Promise.all([put(ticket, 0, 1, f.parts[0]), put(ticket, 0, 2, f.parts[1])]);
  // Two first parts at once each begin an upload; the one that lost goes on with the other's.
  assert.deepEqual(both.map((r) => r.status), [200, 200]);
  assert.equal(bucket.uploads.size, 1);
  await put(ticket, 0, 1, f.parts[0]);
  const ends = await Promise.all([finish(ticket), finish(ticket)]);
  assert.deepEqual(ends.map((r) => r.status).sort(), [200, 409]);
  assert.equal(ends.find((r) => r.status === 409).json.error, "in_progress");
  const text = textOf(filed);
  assert.deepEqual((await finish(ticket)).json.files, [true]);
  assert.equal(textOf(filed), text);
  assert.equal((await put(ticket, 0, 1, f.parts[0])).json.error, "finished");
  assert.equal(bucket.completed, 1);
});

test("after a cut the ticket says what is here, and the rest is enough", async () => {
  const f = apk("base.apk", 2 * PART_BYTES + 5);
  const ticket = (await report([f])).json.files.upload;
  await put(ticket, 0, 2, f.parts[1]);
  assert.deepEqual((await state(ticket)).json.files, [{ stored: false, parts: [2] }]);
  const early = await finish(ticket);
  assert.deepEqual([early.status, early.json.error, early.json.files], [409, "incomplete", [false]]);
  await put(ticket, 0, 1, f.parts[0]);
  await put(ticket, 0, 3, f.parts[2]);
  assert.equal((await finish(ticket)).status, 200);
});

test("a wrong ticket opens nothing, and says nothing of what is stored", async () => {
  const f = apk("base.apk", 10);
  await report([f]);
  for (const [ticket, status, error] of [["nonsense", 400, "invalid_ticket"], ["0a".repeat(16), 404, "unknown_ticket"]]) {
    for (const r of [await state(ticket), await put(ticket, 0, 1, f.bytes), await finish(ticket)]) {
      assert.deepEqual([r.status, r.json.error], [status, error]);
      assert.equal(r.json.files, undefined);
    }
  }
  assert.equal((await call("GET", "/files?ticket=x", undefined, { "X-Report-Key": "no" })).status, 401);
  assert.equal((await call("GET", `/files/${"0a".repeat(16)}/0`)).status, 400, "no address serves a file");
});

test("a part must have the announced size and number, and a file the announced content", async () => {
  const f = apk("base.apk", PART_BYTES + 5);
  const ticket = (await report([f])).json.files.upload;
  assert.equal((await put(ticket, 0, 1, f.parts[1])).json.error, "invalid_part");
  assert.equal((await put(ticket, 0, 3, f.parts[1])).json.error, "invalid_part");
  assert.equal((await put(ticket, 1, 1, f.parts[0])).json.error, "invalid_part");
  bucket.damage = (b) => Buffer.from(b).fill(9, 0, 1);
  await sendAll(ticket, [f]);
  assert.deepEqual([(await finish(ticket)).json.files, kept(), (await state(ticket)).json.files[0].parts], [[false], [], []]);
  bucket.damage = (b) => b;
  await sendAll(ticket, [f]);
  assert.equal((await finish(ticket)).status, 200);
});

test("too large: the report is filed, no file is taken", async () => {
  const f = { name: "base.apk", size: MAX_FILES_BYTES + 1, sha256: "ab".repeat(32), md5: "ab".repeat(16) };
  const r = await report([f]);
  assert.deepEqual([r.status, r.json.files], [201, { upload: null, error: "too_large" }]);
  const half = { ...f, size: 300 * MIB };
  assert.equal((await report([half, { ...half, name: "b.apk" }])).json.files.error, "too_large");
});

test("a malformed list is refused before anything is filed", async () => {
  const r = await report([{ name: "x" }]);
  assert.deepEqual([r.status, r.json.error, gh.issues.size], [400, "invalid_installation_files", 0]);
});

test("without the bucket or the ledger reports are filed and the service says that it takes no files", async () => {
  const offer = await call("GET", "/service");
  assert.deepEqual(offer.json, { ok: true, error: null, files: { max_bytes: MAX_FILES_BYTES, max_files: MAX_FILES, part_bytes: PART_BYTES, days: 30 }, issues: true, replies: true });
  delete env.REPORT_FILES;
  assert.equal((await call("GET", "/service")).json.files, null);
  const r = await report([apk("base.apk", 10)]);
  assert.deepEqual([r.status, r.json.files], [201, { upload: null, error: "not_configured" }]);
  assert.equal((await state("0a".repeat(16))).status, 503);
  env.REPORT_FILES = bucket;
  delete env.LEDGER;
  assert.deepEqual([(await call("GET", "/service")).json.files, (await call("GET", "/service")).json.replies], [null, false]);
});

test("a stored file is not sent again, while it has time left", async () => {
  const f = apk("base.apk", 100);
  const one = await report([f]);
  await sendAll(one.json.files.upload, [f]);
  await finish(one.json.files.upload);
  const other = apk("other.apk", 100, 7);
  ip = "203.0.113.10";
  const two = await report([{ ...f.told, name: "renamed.apk" }, other]);
  assert.deepEqual((await state(two.json.files.upload)).json.files, [{ stored: true, parts: [] }, { stored: false, parts: [] }]);
  await put(two.json.files.upload, 1, 1, other.bytes);
  assert.deepEqual((await finish(two.json.files.upload)).json.files, [true, true]);
  assert.ok(textOf(two).includes("renamed.apk"));
  assert.equal(kept().length, 2);

  // 25 days old: it would be gone before the developer looks.
  bucket.objects.get(kept()[0]).at -= 25 * DAY;
  ip = "203.0.113.11";
  const three = await report([f]);
  assert.equal((await state(three.json.files.upload)).json.files[0].stored, false);
});

test("a file sent under another one's SHA-256 is never taken for it", async () => {
  const real = apk("base.apk", 100);
  const fake = apk("base.apk", 100, 9);
  fake.told.sha256 = real.told.sha256;
  const one = await report([fake]);
  await sendAll(one.json.files.upload, [fake]);
  await finish(one.json.files.upload);
  ip = "203.0.113.10";
  const two = await report([real]);
  assert.equal((await state(two.json.files.upload)).json.files[0].stored, false);
});

test("the user stops: nothing stays, and the ticket is over", async () => {
  const f = apk("base.apk", PART_BYTES + 5);
  const filed = await report([f]);
  const ticket = filed.json.files.upload;
  await put(ticket, 0, 1, f.parts[0]);
  assert.equal((await call("DELETE", `/files?ticket=${ticket}`)).json.cancelled, true);
  assert.deepEqual([bucket.uploads.size, bucket.objects.size], [0, 0]);
  assert.equal((await put(ticket, 0, 2, f.parts[1])).json.error, "unknown_ticket");
  assert.equal((await call("DELETE", `/files?ticket=${ticket}`)).json.cancelled, false);
  assert.ok(!textOf(filed).includes("Installation files"));
});

test("giving up on the rest says in public what did arrive", async () => {
  const files = [apk("base.apk", 100), apk("split_a.apk", PART_BYTES + 1, 2)];
  const filed = await report(files);
  const ticket = filed.json.files.upload;
  await put(ticket, 0, 1, files[0].bytes);
  await put(ticket, 1, 1, files[1].parts[0]);
  assert.deepEqual((await finish(ticket, "&partial=1")).json.files, [true, false]);
  assert.ok(textOf(filed).includes("base.apk") && !textOf(filed).includes("split_a.apk"));
  assert.equal(bucket.uploads.size, 0);
  const none = await report([apk("x.apk", 9, 3)]);
  assert.deepEqual((await finish(none.json.files.upload, "&partial=1")).json.files, [false]);
  assert.ok(!textOf(none).includes("Installation files"));
});

test("failures in the middle can be tried again", async () => {
  const f = apk("base.apk", 100);
  const filed = await report([f]);
  const ticket = filed.json.files.upload;
  bucket.failing.add("part");
  assert.equal((await put(ticket, 0, 1, f.bytes)).status, 503);
  bucket.failing.clear();
  await put(ticket, 0, 1, f.bytes);

  bucket.failing.add("complete");
  assert.equal((await finish(ticket)).json.error, "incomplete");
  bucket.failing.clear();
  assert.deepEqual((await state(ticket)).json.files[0].parts, [], "the file is asked for again");
  await put(ticket, 0, 1, f.bytes);

  bucket.failing.add("put");
  assert.equal((await finish(ticket)).status, 500);
  bucket.failing.clear();
  gh.answer = (method) => (method === "PATCH" ? new Response("{}", { status: 500 }) : undefined);
  assert.equal((await finish(ticket)).json.error, "github_error");
  gh.answer = () => undefined;
  assert.equal((await finish(ticket)).status, 200);
  assert.equal(textOf(filed).split("### Installation files").length, 2);
});

test("an expired ticket is over, and the daily sweep removes what is too old", async () => {
  const f = apk("base.apk", PART_BYTES + 5);
  const ticket = (await report([f])).json.files.upload;
  await put(ticket, 0, 1, f.parts[0]);
  const done = await report([apk("b.apk", 10, 2)]);
  await put(done.json.files.upload, 0, 1, Buffer.alloc(10, 2));
  await finish(done.json.files.upload);
  bucket.objects.set("files/old1", { bytes: Buffer.from("x"), at: Date.now() - 31 * DAY });
  bucket.objects.set("files/old2", { bytes: Buffer.from("x"), at: Date.now() - 30 * DAY });
  bucket.objects.set("files/zyoung", { bytes: Buffer.from("x"), at: Date.now() - 29 * DAY });

  const real = Date.now;
  Date.now = () => real() + DAY + 1000;
  try {
    assert.equal((await put(ticket, 0, 2, f.parts[1])).json.error, "unknown_ticket");
    Date.now = real;
    const waits = [];
    await worker.scheduled({}, env, { waitUntil: (p) => waits.push(p) });
    await Promise.all(waits);
    assert.equal(bucket.uploads.size, 1, "a ticket that still runs is left alone");
    assert.ok(!bucket.objects.has("files/old1") && !bucket.objects.has("files/old2") && bucket.objects.has("files/zyoung"));
    Date.now = () => real() + DAY + 1000;
    await worker.scheduled({}, env, { waitUntil: (p) => waits.push(p) });
    await Promise.all(waits);
    assert.equal(bucket.uploads.size, 0);
    assert.ok(![...env.LEDGER.data.keys()].some((k) => k.startsWith("ticket/")));
  } finally {
    Date.now = real;
  }
});

test("the daily limits: per address, in all, and what is stored in all", async () => {
  Object.assign(env, { FILES_DAY_ADDRESS_MB: "2", FILES_DAY_TOTAL_MB: "3", FILES_STORED_MB: "4" });
  const ask = async (seed, size = 1.5 * MIB) => {
    const r = await report([apk("base.apk", size, seed)], { description: `Report number ${seed}`, package: `com.example.a${seed}` });
    assert.equal(r.status, 201, "the report itself is always filed");
    return r.json.files;
  };
  assert.equal((await ask(1)).error, null);
  assert.equal((await ask(2)).error, "too_many", "the address");
  ip = "2001:db8::1";
  const second = await ask(3);
  assert.equal(second.error, null);
  ip = "203.0.113.77";
  assert.equal((await ask(4)).error, "too_many", "the day");
  // What was cancelled makes room again for the others.
  await call("DELETE", `/files?ticket=${second.upload}`);
  assert.equal((await ask(5)).error, null);
  env.FILES_DAY_TOTAL_MB = "100";
  ip = "203.0.113.78";
  assert.equal((await ask(6)).error, "storage_full");
  const stored = JSON.stringify([...env.LEDGER.data]);
  assert.ok(!stored.includes("203.0.113") && !stored.includes("2001:db8"), "no address is kept");
});

test("two at once cannot share the last room", async () => {
  Object.assign(env, { FILES_DAY_TOTAL_MB: "2" });
  const both = await Promise.all([1, 2].map((n) => report([apk("base.apk", 1.5 * MIB, n)], { package: `com.example.a${n}` })));
  assert.deepEqual(both.map((r) => r.json.files.error).sort(), [null, "too_many"].sort());
});

test("files of a repeated crash belong to its comment", async () => {
  const crash = { kind: "crash", reason: "exception", crash: "java.lang.IllegalStateException: x" };
  const f = apk("base.apk", 10);
  await report(undefined, crash);
  ip = "203.0.113.10";
  const two = await report([f], crash);
  assert.equal(two.json.duplicate, true);
  await put(two.json.files.upload, 0, 1, f.bytes);
  await finish(two.json.files.upload);
  const [comment] = gh.commentsOf(two.json.issue);
  assert.ok(comment.body.includes("base.apk") && !textOf(two).includes("base.apk"));
  assert.ok(bucket.objects.has(`issue/${two.json.issue}/comment-${comment.id}.json`));
});

test("a full log leaves room for every file's line", async () => {
  const files = Array.from({ length: MAX_FILES }, (_, i) => apk(`split_config.${"x".repeat(90)}${i}.apk`, 10, i + 1));
  const filed = await report(files, { log: "@ line\n".repeat(MAX_LOG / 7), description: "<".repeat(2000) });
  await sendAll(filed.json.files.upload, files);
  assert.equal((await finish(filed.json.files.upload)).status, 200);
  assert.ok(textOf(filed).length <= MAX_ISSUE_BODY, String(textOf(filed).length));
  const told = files.map((f) => f.told);
  assert.ok(filesText("0".repeat(32), told).length <= filesRoom(told));
});

/** What the ledger says is taken today. */
const taken = () => [...env.LEDGER.data].filter(([k]) => k.startsWith("day/")).reduce((sum, [, v]) => sum + v.bytes, 0);

/** Runs `work` while the clock stands `ms` later. */
async function later(ms, work) {
  const real = Date.now;
  Date.now = () => real() + ms;
  try {
    return await work();
  } finally {
    Date.now = real;
  }
}

/** Holds the calls of `name` on a multipart upload until `go`; `reached` is over when the first is there. */
function hold(name, more = {}) {
  let go;
  let there;
  const wait = new Promise((r) => (go = r));
  const reached = new Promise((r) => (there = r));
  const real = bucket.resumeMultipartUpload;
  let first = true;
  bucket.resumeMultipartUpload = (key, id) => {
    const upload = real(key, id);
    const own = upload[name];
    return { ...upload, ...more, [name]: async (...args) => {
      if (first) {
        first = false;
        there();
        await wait;
      }
      return own(...args);
    } };
  };
  return { go, reached };
}

test("the parts of a file that could not be put together do not stay", async () => {
  const f = apk("base.apk", PART_BYTES + 5);
  const ticket = (await report([f])).json.files.upload;
  await sendAll(ticket, [f]);
  bucket.failing.add("complete");
  assert.equal((await finish(ticket)).json.error, "incomplete");
  bucket.failing.clear();
  assert.equal(bucket.uploads.size, 0);
  await sendAll(ticket, [f]);
  assert.equal((await finish(ticket)).status, 200);
  assert.equal(bucket.uploads.size, 0);
});

test("stopping after a file was put together deletes it before its room is free", async () => {
  const f = apk("base.apk", 100);
  const ticket = (await report([f])).json.files.upload;
  await put(ticket, 0, 1, f.bytes);
  // The worker is stopped after R2 made the file and before the ledger heard of it.
  const t = env.LEDGER.data.get(`ticket/${ticket}`);
  await bucket.resumeMultipartUpload(t.files[0].key, t.files[0].upload).complete([{ partNumber: 1, etag: t.files[0].received[1] }]);
  assert.equal(taken(), 100);

  const real = bucket.delete;
  bucket.delete = async () => {
    throw new Error("delete failed");
  };
  const failed = await call("DELETE", `/files?ticket=${ticket}`);
  assert.deepEqual([failed.status, failed.json.cancelled, taken()], [503, undefined, 100], "not free while it is there, and not said to be deleted");
  assert.equal((await put(ticket, 0, 1, f.bytes)).json.error, "unknown_ticket");
  bucket.delete = real;
  await worker.scheduled({}, env, { waitUntil: (p) => (env.done = p) });
  await env.done;
  assert.deepEqual([kept(), taken(), [...env.LEDGER.data.keys()].filter((k) => k.startsWith("ticket/"))], [[], 0, []]);

  const other = (await report([f], { package: "com.example.b" })).json.files.upload;
  await put(other, 0, 1, f.bytes);
  const again = env.LEDGER.data.get(`ticket/${other}`).files[0];
  await bucket.resumeMultipartUpload(again.key, again.upload).complete([{ partNumber: 1, etag: again.received[1] }]);
  assert.equal((await call("DELETE", `/files?ticket=${other}`)).json.cancelled, true);
  assert.deepEqual([kept(), taken()], [[], 0]);
});

test("a finish that takes over a minute, and the one that comes meanwhile, count and answer once", async () => {
  const files = [apk("base.apk", 100), apk("never.apk", 50, 2)];
  const filed = await report(files);
  const ticket = filed.json.files.upload;
  await put(ticket, 0, 1, files[0].bytes);
  const { go, reached } = hold("complete");
  const slow = finish(ticket, "&partial=1");
  await reached;
  const second = await later(61_000, () => finish(ticket, "&partial=1"));
  assert.deepEqual([second.status, second.json.files, taken()], [200, [true, false], 100]);
  go();
  assert.deepEqual((await slow).json.files, [true, false]);
  assert.equal(taken(), 100, "given back once");
  assert.deepEqual((await finish(ticket)).json.files, [true, false]);
  assert.equal(kept().length, 1);
  assert.equal(textOf(filed).split("### Installation files").length, 2);
});

test("a finish that comes back after the user stopped leaves nothing", async () => {
  const f = apk("base.apk", 100);
  const filed = await report([f]);
  const ticket = filed.json.files.upload;
  await put(ticket, 0, 1, f.bytes);
  // The end was asked of R2 before the upload could be aborted.
  const { go, reached } = hold("complete", { abort: async () => {} });
  const slow = finish(ticket);
  await reached;
  assert.equal((await later(61_000, () => call("DELETE", `/files?ticket=${ticket}`))).json.cancelled, true);
  go();
  assert.equal((await slow).json.error, "unknown_ticket");
  assert.deepEqual([kept(), taken()], [[], 0]);
  assert.ok(!textOf(filed).includes("Installation files"));
});

test("nothing another upload does touches a stored file", async () => {
  const f = apk("base.apk", 100);
  const one = (await report([f])).json.files.upload;
  await sendAll(one, [f]);
  await finish(one);
  const [key] = kept();
  const whole = sha256(bucket.objects.get(key).bytes);
  const intact = () => assert.equal(sha256(bucket.objects.get(key).bytes), whole);

  // The public hashes with a size of 1, and with the true size but other bytes.
  ip = "203.0.113.10";
  const small = (await report([{ ...f.told, size: 1 }])).json.files.upload;
  await put(small, 0, 1, Buffer.from("x"));
  await finish(small, "&partial=1");
  intact();
  // The object is older than what is used again, so the file is asked for.
  bucket.objects.get(key).at -= 25 * DAY;
  ip = "203.0.113.11";
  const fake = (await report([f])).json.files.upload;
  await put(fake, 0, 1, Buffer.alloc(100, 9));
  assert.equal((await finish(fake)).json.error, "incomplete");
  intact();
  await call("DELETE", `/files?ticket=${fake}`);
  intact();

  // Who uses a stored file again and stops does not delete it either.
  bucket.objects.get(key).at = Date.now();
  ip = "203.0.113.12";
  const shared = (await report([f])).json.files.upload;
  assert.equal((await state(shared)).json.files[0].stored, true);
  assert.equal((await call("DELETE", `/files?ticket=${shared}`)).json.cancelled, true);
  intact();
});

test("a ticket is good for so many parts and no more", async () => {
  const f = apk("base.apk", 100);
  const ticket = (await report([f])).json.files.upload;
  let sent = 0;
  while ((await put(ticket, 0, 1, f.bytes)).status === 200 && sent < 500) {
    sent++;
  }
  assert.equal(sent, 44);
  assert.equal((await put(ticket, 0, 1, f.bytes)).json.error, "too_many_parts");
  assert.equal((await finish(ticket)).status, 200, "what is here still counts");
});

test("a stop is refused once the issue may name the files", async () => {
  const f = apk("base.apk", 100);
  const filed = await report([f]);
  const ticket = filed.json.files.upload;
  await put(ticket, 0, 1, f.bytes);
  const real = globalThis.fetch;
  globalThis.fetch = async (url, init) => {
    const r = await real(url, init);
    if (init.method === "PATCH") {
      throw new Error("the connection was cut");
    }
    return r;
  };
  assert.equal((await finish(ticket)).status, 500);
  globalThis.fetch = real;
  assert.ok(textOf(filed).includes("base.apk"));
  assert.equal((await call("DELETE", `/files?ticket=${ticket}`)).json.cancelled, false);
  assert.equal((await finish(ticket)).status, 200);
  assert.equal(kept().length, 1);
});
