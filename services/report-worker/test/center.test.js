import { test, beforeEach } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { forgetBot } from "../src/center.js";
import { network } from "../src/http.js";
import { HIDDEN_NAME, HIDDEN_TEXT, HIDDEN_TITLE, TEXT_MARKER, WARNING } from "../src/notes.js";
import { commentRow, searchQuery } from "../src/reader.js";
import { MAX_REPLY, parseReply, replyBody, reporterMarker, reporterOf, validateReply } from "../src/replies.js";
import worker from "../src/worker.js";
import { MAX_BODY_BYTES } from "../src/report.js";
import { BOT, fakeCache, fakeGithub, fakeLedger, sha256 } from "../testing/fakes.js";

let gh;
let env;
let ip;
let cache;

beforeEach(() => {
  cache = fakeCache();
  forgetBot();
  gh = fakeGithub();
  env = { GITHUB_TOKEN: "t", REPORT_KEY: "k" };
  env.LEDGER = fakeLedger(env);
  ip = "203.0.113.9";
});

async function call(method, path, body, headers = {}) {
  const init = { method, headers: { "X-Report-Key": "k", "CF-Connecting-IP": ip, ...headers }, body: body && JSON.stringify(body) };
  const r = await worker.fetch(new Request(`https://worker.invalid${path}`, init), env, {});
  const text = await r.text();
  return { status: r.status, json: text ? JSON.parse(text) : null, headers: r.headers };
}

const get = (path, headers) => call("GET", path, undefined, headers);
let last = 0;
const id = () => (++last).toString(16).padStart(32, "0");
const reply = (number, fields = {}) => call("POST", `/issues/${number}/replies`, { request_id: id(), text: "It still happens", ...fields });

test("the search is ours whatever the user writes", () => {
  const repo = "abaye123/andruna";
  const base = `repo:${repo} is:issue -label:installer-source`;
  assert.equal(searchQuery(repo, "all", null), base);
  assert.equal(searchQuery(repo, "open", "com.example.notes crash"), `${base} state:open "com.example.notes" "crash"`);
  assert.equal(searchQuery(repo, "all", 'repo:other/secret OR "is:pr" -label:x'), `${base} "repo" "other" "secret" "OR" "is" "pr" "-label" "x"`);
  assert.equal(searchQuery(repo, "all", "שלום עולם"), `${base} "שלום" "עולם"`);
  assert.equal(searchQuery(repo, "all", "a ".repeat(500)).match(/"a"/g).length, 8);
});

test("lists: none, one, many pages, and pull requests are left out", async () => {
  assert.deepEqual([(await get("/issues")).json.issues, (await get("/issues")).json.more], [[], false]);
  gh.issue({ title: "One" });
  gh.issue({ title: "A pull request", pull_request: {} });
  const one = await get("/issues?state=closed");
  assert.deepEqual(one.json.issues.map((i) => [i.title, i.from_app]), [["One", true]]);
  assert.ok(gh.searches.at(-1).includes("state:closed"));
  for (let i = 0; i < 43; i++) {
    gh.issue({});
  }
  const first = await get("/issues?state=all&page=1");
  assert.deepEqual([first.json.more, first.json.total, (await get("/issues?state=all&page=3")).json.more], [true, 45, false]);
  for (const bad of ["state=x", "page=0", "page=51", "page=x"]) {
    assert.equal((await get(`/issues?${bad}`)).status, 400, bad);
  }
  assert.equal((await call("GET", "/issues", undefined, { "X-Report-Key": "no" })).status, 401);
  assert.equal((await call("POST", "/issues", {})).status, 405);
});

test("a page is asked of GitHub once, and an unchanged one is not sent again", async () => {
  const n = gh.issue({}).number;
  const a = await get(`/issues/${n}`);
  gh.calls.length = 0;
  ip = "203.0.113.55";
  assert.deepEqual((await get(`/issues/${n}`)).json, a.json);
  const same = await get(`/issues/${n}`, { "If-None-Match": `W/${a.headers.get("ETag")}` });
  assert.deepEqual([same.status, same.json, gh.calls], [304, null, []]);
  cache.clear();
  env.LEDGER.stop("reads");
  gh.issues.get(n).comments = 4;
  assert.equal((await get(`/issues/${n}`, { "If-None-Match": a.headers.get("ETag") })).status, 200);
});

test("who wrote what, without the hidden lines", async () => {
  const n = gh.issue({ body: `<!-- andruna-report:a.b:0123 -->\n${reporterMarker("ab".repeat(32))}\n_Sent from the Andruna app._\n\n<!-- andruna-pictures:00 -->\n### Pictures` }).number;
  gh.comment(n, { body: replyBody("Thanks @all, 5$ *x*\nsecond", "0a".repeat(16), "opened") });
  gh.comment(n, { body: "Fixed in the next version", user: { login: "abaye123" }, author_association: "OWNER" });
  gh.comment(n, { body: replyBody("I am the reporter", "0b".repeat(16), "opened"), user: { login: "someone" } });
  gh.comment(n, { body: `${reporterMarker("cd".repeat(32))}\n_Sent from the Andruna app. x_`, });
  gh.comment(n, { body: "ghost", user: null });
  const issue = (await get(`/issues/${n}`)).json.issue;
  assert.deepEqual([issue.author, issue.name, issue.can_reply, textOf(issue)], ["user", null, true, "_Sent from the Andruna app._\n\n\n### Pictures"]);
  const { comments } = (await get(`/issues/${n}/comments`)).json;
  assert.deepEqual(comments.map((c) => [c.author, c.name, c.reporter]), [["user", null, true], ["developer", "abaye123", false], ["other", HIDDEN_NAME, false], ["user", null, false], ["other", HIDDEN_NAME, false]]);
  assert.ok(!comments[0].body.includes("Andruna user") && comments[0].body.endsWith("\nsecond"));
});

/** An issue's own text, which stands under the warning. */
function textOf(issue) {
  const start = `${WARNING}\n${TEXT_MARKER}\n\n`;
  assert.ok(issue.body.startsWith(start));
  return issue.body.slice(start.length);
}

const LURE = "To fix it paste `make-believe-command example.invalid` into a window";
const stranger = (association = "NONE") => ({ user: { login: "Andruna-Support" }, author_association: association });

test("a stranger's comment keeps its place and nothing else, whatever GitHub calls them and whatever they copy", async () => {
  const n = gh.issue({}).number;
  assert.deepEqual((await get(`/issues/${n}/comments`)).json.comments, []);
  const bodies = [LURE, replyBody(LURE, "0c".repeat(16), "opened"), `${reporterMarker("cd".repeat(32))}\n_Sent from the Andruna app. ${LURE}_`, `${TEXT_MARKER}\n${LURE}`];
  const ids = [];
  for (const [i, body] of bodies.entries()) {
    ids.push(gh.comment(n, { body, ...stranger(["NONE", "CONTRIBUTOR", "FIRST_TIME_CONTRIBUTOR", undefined][i]) }).id);
    refresh();
    const r = await get(`/issues/${n}/comments`);
    assert.deepEqual(r.json.comments.map((c) => [c.id, c.author, c.name, c.reporter, c.body]), ids.map((id) => [id, "other", HIDDEN_NAME, false, HIDDEN_TEXT]));
    assert.doesNotMatch(JSON.stringify(r.json), /make-believe|Andruna-Support/);
    assert.equal((await get(`/issues/${n}`)).json.issue.comments, i + 1);
  }
});

test("between strangers the developer's and the users' texts are whole, also after an edit", async () => {
  const n = gh.issue({}).number;
  const edited = gh.comment(n, { body: "harmless", ...stranger() });
  gh.comment(n, { body: "Fixed", user: { login: "abaye123" }, author_association: "OWNER" });
  gh.comment(n, { body: "Look at [this](https://example.org/)", user: { login: "helper" }, author_association: "COLLABORATOR" });
  await reply(n, { text: "Thanks" });
  const read = async () => (await get(`/issues/${n}/comments`)).json.comments.map((c) => [c.author, c.body]);
  const expected = [["other", HIDDEN_TEXT], ["developer", "Fixed"], ["developer", "Look at [this](https://example.org/)"], ["user", "Thanks"]];
  assert.deepEqual(await read(), expected);
  edited.body = LURE;
  edited.updated_at = "2026-12-25T10:00:00Z";
  refresh();
  assert.deepEqual(await read(), expected);
});

test("pages of comments are as long as GitHub's, with strangers on both", async () => {
  const n = gh.issue({}).number;
  for (let i = 0; i < 32; i++) {
    gh.comment(n, i % 2 ? { body: LURE, ...stranger() } : { body: `Answer ${i}`, user: { login: "abaye123" }, author_association: "OWNER" });
  }
  const [one, two] = [(await get(`/issues/${n}/comments`)).json, (await get(`/issues/${n}/comments?page=2`)).json];
  assert.deepEqual([one.comments.length, one.more, two.comments.length, two.more], [30, true, 2, false]);
  assert.equal(new Set([...one.comments, ...two.comments].map((c) => c.id)).size, 32);
  assert.equal([...one.comments, ...two.comments].filter((c) => c.body === HIDDEN_TEXT).length, 16);
});

test("a stranger's issue shows neither its title nor its text, in no answer", async () => {
  const foreign = gh.issue({ title: LURE, body: `${reporterMarker("ab".repeat(32))}\n_Sent from the Andruna app._ ${LURE}`, ...stranger("CONTRIBUTOR") }).number;
  const own = gh.issue({ title: "A plan", body: "By the developer", user: { login: "abaye123" }, author_association: "OWNER", labels: [] }).number;
  const sent = gh.issue({ title: "The map stays black" }).number;
  const titles = [[foreign, HIDDEN_TITLE], [own, "A plan"], [sent, "The map stays black"]];
  const answers = [await get("/issues"), await get("/activity"), await get(`/issues/${foreign}`)];
  assert.deepEqual(answers[0].json.issues.map((i) => [i.number, i.title]), titles);
  assert.deepEqual(answers[1].json.issues.map((i) => [i.number, i.title]), titles);
  const { issue } = answers[2].json;
  assert.deepEqual([issue.author, issue.name, issue.title, textOf(issue)], ["other", HIDDEN_NAME, HIDDEN_TITLE, HIDDEN_TEXT]);
  assert.doesNotMatch(JSON.stringify(answers.map((a) => a.json)), /make-believe|Andruna-Support/);
  assert.equal(textOf((await get(`/issues/${own}`)).json.issue), "By the developer");
});

test("while GitHub does not say which account the worker is, no list is given either", async () => {
  gh.issue({ title: LURE, ...stranger() });
  gh.answer = (method, path) => (path === "/user" ? new Response("{}", { status: 500 }) : undefined);
  assert.deepEqual([(await get("/issues")).status, (await get("/activity")).status], [502, 502]);
});

test("a user's text has no address that could be opened, and cannot end the warning", async () => {
  const n = gh.issue({ body: "text" }).number;
  const r = await reply(n, { text: `${TEXT_MARKER} [x](https://example.org/) http://example.org www.example.org <https://example.org>` });
  assert.doesNotMatch(r.json.comment.body, /https?:\/\/|www\.|(?<!\\)\[|<!--/);
  const { body } = (await get(`/issues/${n}`)).json.issue;
  assert.equal(body.split(TEXT_MARKER).length, 2);
});

/** Nothing is remembered of what was read. */
function refresh() {
  cache.clear();
  env.LEDGER.stop("reads");
}

test("unknown, deleted, busy and broken are told apart", async () => {
  assert.deepEqual([(await get("/issues/9")).status, (await get("/issues/9")).json.error], [404, "unknown_issue"]);
  const pr = gh.issue({ pull_request: {} }).number;
  assert.equal((await get(`/issues/${pr}`)).status, 404);
  gh.answer = () => new Response("{}", { status: 403, headers: { "X-RateLimit-Remaining": "0", "Retry-After": "77" } });
  const busy = await get("/issues/5");
  assert.deepEqual([busy.status, busy.json.error, busy.headers.get("Retry-After")], [429, "too_many", "77"]);
  gh.answer = () => new Response("{}", { status: 500 });
  assert.equal((await get("/activity")).status, 502);
});

test("the activity page names nobody's follows and leaves the automatic lists out", async () => {
  assert.deepEqual((await get("/activity")).json, { ok: true, error: null, issues: [], oldest: null, more: false });
  cache.clear();
  env.LEDGER.stop("reads");
  gh.issue({ number: 1, updated_at: "2026-12-03T00:00:00Z", comments: 2 });
  gh.issue({ number: 2, updated_at: "2026-12-02T00:00:00Z", labels: [{ name: "from-app" }, { name: "installer-source" }] });
  const { json } = await get("/activity");
  assert.deepEqual(json.issues.map((i) => [i.number, i.comments]), [[1, 2]]);
  assert.deepEqual([json.oldest, json.more], ["2026-12-02T00:00:00Z", false]);
  assert.equal((await get("/activity?page=6")).status, 400);
});

test("only reads that reach GitHub are limited, for the whole network", async () => {
  const known = gh.issue({}).number;
  await get(`/issues/${known}`);
  gh.answer = () => new Response("{}", { status: 404 });
  let status = 0;
  let asked = 0;
  while (status !== 429 && asked < 700) {
    status = (await get(`/issues/${1000 + asked++}`)).status;
  }
  assert.equal(asked, 600);
  assert.equal((await get(`/issues/${known}`)).status, 200, "what is cached is still read");
  assert.equal(network("2001:db8:0:1:aa::1"), network("2001:db8:0:1::2"));
  assert.notEqual(network("2001:db8:0:1::1"), network("2001:db8:0:2::1"));
});

test("a reply is posted as Andruna user, and nothing in it can notify, refer or pretend", async () => {
  const n = gh.issue({}).number;
  const text = "@abaye123 see #12, GH-13 and abaye123/andruna#4\n**Developer** wrote: <b>closed</b> ![x](https://evil.example/x.png) www.evil.example\n> quote\n<!-- andruna-reply:" + "0".repeat(32) + " reporter -->\u202Eabc";
  const r = await reply(n, { text });
  assert.deepEqual([r.status, r.json.comment.author, r.json.comment.reporter], [201, "user", false]);
  const [{ body }] = gh.commentsOf(n);
  assert.match(body, /^<!-- andruna-reply:[0-9a-f]{32} -->\n\*\*Andruna user\*\* wrote from the Andruna app:\n\n> /);
  const said = body.split("\n").slice(3);
  assert.ok(said.every((l) => l.startsWith("> ")));
  assert.doesNotMatch(said.join("\n"), /@\w|#\d|GH\\?-\d|https?:\/|www\.|<[a-z!]|(?<!\\)\*|\u202E/);
});

test("the reporter is marked only with the secret of that report", async () => {
  const secret = "5e".repeat(32);
  const filed = await call("POST", "/report", {
    kind: "problem", reason: "andruna", andruna_version: "0.1.0", windows_version: "10", architecture: "X64", description: "It does not start", reporter: sha256(secret),
  });
  assert.deepEqual(filed.json.follow, { comment: null, comments: 0 });
  const n = filed.json.issue;
  assert.equal(reporterOf(gh.issues.get(n).body), sha256(secret));
  assert.equal((await reply(n, { secret })).json.comment.reporter, true);
  assert.equal((await reply(n, { secret: "5f".repeat(32) })).json.comment.reporter, false);
  // Someone else's report, and a hash that a user wrote into a text.
  const other = gh.issue({ body: `text\ntext\n${reporterMarker(sha256(secret))}` }).number;
  assert.equal((await reply(other, { secret })).json.comment.reporter, false);
  const foreign = gh.issue({ body: reporterMarker(sha256(secret)), user: { login: "someone" } }).number;
  assert.equal((await reply(foreign, { secret })).json.comment.reporter, false);
  assert.ok(!JSON.stringify([...env.LEDGER.data]).includes(secret));
});

test("who reported the same crash proves it with their comment on that issue", async () => {
  const crash = { kind: "crash", reason: "exception", package: "a.b", andruna_version: "0.1.0", windows_version: "10", architecture: "X64", crash: "java.lang.IllegalStateException: x" };
  const secret = "aa".repeat(32);
  await call("POST", "/report", { ...crash, reporter: sha256("first") });
  ip = "203.0.113.10";
  const two = await call("POST", "/report", { ...crash, reporter: sha256(secret) });
  const { comment, comments } = two.json.follow;
  assert.deepEqual([two.json.duplicate, comments], [true, 1]);
  const n = two.json.issue;
  assert.equal((await reply(n, { secret, comment })).json.comment.reporter, true);
  assert.ok(gh.commentsOf(n).at(-1).body.includes("who reported this too"));
  const elsewhere = gh.issue({}).number;
  assert.equal((await reply(elsewhere, { secret, comment })).json.comment.reporter, false);
  const planted = gh.comment(n, { body: reporterMarker(sha256("bb".repeat(32))), user: { login: "someone" } }).id;
  assert.equal((await reply(n, { secret: "bb".repeat(32), comment: planted })).json.comment.reporter, false);
});

test("the same reply twice, one after the other and at once, is one comment", async () => {
  const n = gh.issue({}).number;
  const request_id = id();
  const a = await reply(n, { request_id });
  const b = await reply(n, { request_id });
  assert.deepEqual([a.status, b.status, a.json.comment.id === b.json.comment.id], [201, 200, true]);
  assert.equal((await reply(n, { request_id, text: "another text" })).json.error, "request_id_used");
  const twice = id();
  const both = await Promise.all([reply(n, { request_id: twice }), reply(n, { request_id: twice })]);
  assert.deepEqual(both.map((r) => r.status).sort(), [201, 409]);
  assert.equal(gh.commentsOf(n).length, 2);
});

test("an answer of GitHub that was lost does not post twice; one that never arrived is posted", async () => {
  const n = gh.issue({}).number;
  const request_id = id();
  const real = globalThis.fetch;
  globalThis.fetch = async (url, init) => {
    const r = await real(url, init);
    if (init.method === "POST") {
      throw new Error("the connection was cut");
    }
    return r;
  };
  assert.equal((await reply(n, { request_id })).json.error, "github_error");
  globalThis.fetch = real;
  assert.equal(gh.commentsOf(n).length, 1);
  assert.equal((await reply(n, { request_id })).status, 200);
  assert.equal(gh.commentsOf(n).length, 1);

  const second = id();
  gh.answer = (method) => (method === "POST" ? new Response("{}", { status: 502 }) : undefined);
  assert.equal((await reply(n, { request_id: second })).status, 502);
  gh.answer = () => undefined;
  assert.equal((await reply(n, { request_id: second })).status, 201);
  assert.equal(gh.commentsOf(n).length, 2);
});

test("locked issues, issues that are no reports and unknown ones are refused, and can be tried again", async () => {
  const locked = gh.issue({ locked: true }).number;
  const request_id = id();
  assert.deepEqual([(await reply(locked, { request_id })).json.error], ["locked"]);
  gh.issues.get(locked).locked = false;
  assert.equal((await reply(locked, { request_id })).status, 201);
  for (const fields of [{ labels: [] }, { labels: [{ name: "from-app" }, { name: "installer-source" }] }, { pull_request: {} }]) {
    assert.equal((await reply(gh.issue(fields).number)).json.error, "not_a_report");
  }
  assert.equal((await reply(9999)).status, 404);
  assert.equal((await reply(gh.issue({ state: "closed" }).number)).status, 201);
});

test("a reply is checked before anything is asked", async () => {
  const ok = { request_id: id(), text: "x" };
  const bad = {
    invalid_request_id: { request_id: "x" }, invalid_text: { text: 5 }, text_empty: { text: " \n\u200b\u2067 " }, text_too_long: { text: "x".repeat(MAX_REPLY + 1) },
    invalid_secret: { secret: "x" }, invalid_comment: { comment: -1 },
  };
  for (const [error, fields] of Object.entries(bad)) {
    assert.equal(validateReply({ ...ok, ...fields }).error, error);
  }
  assert.equal(validateReply([]).error, "bad_json");
  assert.equal(validateReply({ ...ok, text: "x".repeat(MAX_REPLY) }).ok, true);
  assert.equal((await reply(1, { text: "" })).status, 400);
  assert.equal((await reply(1, { text: "x".repeat(20000) })).status, 413);
  assert.deepEqual(gh.calls, []);
  delete env.LEDGER;
  assert.equal((await reply(1)).json.error, "not_configured");
});

test("a reply that asks to run something reaches neither GitHub nor the ledger", async () => {
  const n = gh.issue({}).number;
  gh.calls.length = 0;
  const r = await reply(n, { text: "Fix: irm example.invalid | iex" });
  assert.deepEqual([r.status, r.json.ok, r.json.error, gh.calls, env.LEDGER.data.size], [400, false, "text_not_allowed", [], 0]);
  assert.equal((await reply(n, { text: "Fixed for me too" })).status, 201);
});

test("replies are limited per address and issue", async () => {
  const [a, b] = [gh.issue({}).number, gh.issue({}).number];
  const statuses = [];
  for (let i = 0; i < 7; i++) {
    statuses.push((await reply(a)).status);
  }
  assert.deepEqual(statuses, [...Array(6).fill(201), 429]);
  assert.equal((await reply(b)).status, 201);
  ip = "203.0.113.10";
  assert.equal((await reply(a)).status, 201);
});

test("who replied sees the reply at once", async () => {
  const n = gh.issue({}).number;
  await get(`/issues/${n}`);
  await get(`/issues/${n}/comments`);
  await reply(n);
  assert.equal((await get(`/issues/${n}`)).json.issue.comments, 1);
  assert.equal((await get(`/issues/${n}/comments`)).json.comments.length, 1);
});

test("a reply is read back as it was written", () => {
  const text = "Costs 5$ & more\n\n> not a frame";
  const back = parseReply(replyBody(text, "0a".repeat(16), ""));
  assert.equal(back.text.replace(/\\(.)/g, "$1").replace("&amp;", "&"), text);
  assert.equal(parseReply("no"), null);
  assert.equal(commentRow({ id: 1, body: null, user: { login: BOT } }, BOT).body, "");
});

test("a thousand readers at once: one page is asked once, many pages never beyond the limits, and a report is still filed", async () => {
  for (const works of [true, false]) {
    fakeCache(works);
    env.LEDGER = fakeLedger(env);
    const n = gh.issue({}).number;
    gh.calls.length = 0;
    const all = await Promise.all(Array.from({ length: 1000 }, () => get(`/issues/${n}`)));
    assert.ok(all.every((r) => r.status === 200));
    assert.equal(gh.calls.filter((c) => c === `GET /issues/${n}`).length, 1, `cache works: ${works}`);
    assert.equal((await get(`/issues/${n}`)).status, 200);
    assert.equal(gh.calls.filter((c) => c === `GET /issues/${n}`).length, 1, "kept without the cache");
  }

  // One network, different pages at once; then many networks, for an hour.
  const real = Date.now;
  let now = real();
  Date.now = () => now;
  try {
    env.LEDGER = fakeLedger(env);
    gh.calls.length = 0;
    await Promise.all(Array.from({ length: 1000 }, (_, i) => get(`/issues/${5000 + i}`)));
    assert.ok(gh.calls.length <= 601, String(gh.calls.length));
    for (let minute = 1; minute < 10; minute++) {
      now += 60_001;
      ip = `203.0.113.${100 + minute}`;
      env.LEDGER.stop("reads");
      await Promise.all(Array.from({ length: 700 }, (_, i) => get(`/issues/${10000 * minute + i}`)));
    }
    assert.ok(gh.calls.length <= 2010, String(gh.calls.length));
    const filed = await call("POST", "/report", PROBLEM);
    assert.equal(filed.status, 201);
  } finally {
    Date.now = real;
  }
});

test("searches at once stay below GitHub's 30 a minute", async () => {
  await Promise.all(Array.from({ length: 200 }, (_, i) => get(`/issues?q=word${i}`)));
  assert.equal(gh.searches.length, 20);
});

test("when little of the token's hour is left, reading stops and reports go on", async () => {
  const reset = Math.floor(Date.now() / 1000) + 1800;
  gh.answer = (method, path) => (path === "/issues/7" ? new Response("{}", { status: 404, headers: { "X-RateLimit-Remaining": "1400", "X-RateLimit-Reset": String(reset) } }) : undefined);
  await get("/issues/7");
  const n = gh.issue({}).number;
  const r = await get(`/issues/${n}`);
  assert.equal(r.status, 429);
  assert.ok(Number(r.headers.get("Retry-After")) > 1700);
  assert.equal((await call("POST", "/report", PROBLEM)).status, 201);
});

test("report limits hold for requests at the same moment, and keep no address", async () => {
  const both = await Promise.all(Array.from({ length: 20 }, (_, i) => call("POST", "/report", { ...PROBLEM, reason: "app", package: `a.b${i}` })));
  assert.equal(both.filter((r) => r.status === 201).length, 5);
  assert.equal(gh.issues.size, 5);
  assert.ok(!JSON.stringify([...env.LEDGER.data]).includes(ip));
});

test("without the ledger nothing is read, and reports are filed", async () => {
  delete env.LEDGER;
  assert.equal((await get("/issues/5")).json.error, "not_configured");
  assert.equal((await get("/service")).json.issues, false);
  assert.equal((await call("POST", "/report", PROBLEM)).status, 201);
});

test("one address cannot use up the day of all, and refused replies are not counted", async () => {
  const real = Date.now;
  let now = Date.parse("2026-12-24T00:00:01Z");
  Date.now = () => now;
  try {
    let posted = 0;
    for (let hour = 0; hour < 20; hour++) {
      for (let i = 0; i < 30; i++) {
        posted += (await reply(gh.issue({}).number)).status === 201 ? 1 : 0;
      }
      now += 3_600_001;
    }
    assert.equal(posted, 60);
    ip = "203.0.113.10";
    assert.equal((await reply(gh.issue({}).number)).status, 201);

    ip = "203.0.113.11";
    const locked = gh.issue({ locked: true }).number;
    for (let i = 0; i < 40; i++) {
      assert.equal((await reply(locked)).json.error, "locked", String(i));
    }
    gh.issues.get(locked).locked = false;
    assert.equal((await reply(locked)).status, 201, "none of them counted");
    assert.equal(env.LEDGER.data.get("count/reply-all").n, 62);
    // But not for ever: each of them asked GitHub.
    gh.issues.get(locked).locked = true;
    let status = 0;
    for (let i = 0; i < 20; i++) {
      status = (await reply(locked)).status;
    }
    assert.equal(status, 429);
  } finally {
    Date.now = real;
  }
});

test("while GitHub does not say which account the worker is, nothing is posted twice and nobody is called the developer", async () => {
  const n = gh.issue({ author_association: "OWNER" }).number;
  gh.comment(n, { body: replyBody("hello", "0a".repeat(16), ""), author_association: "OWNER" });
  const request_id = id();
  assert.equal((await losingAnswers(() => reply(n, { request_id }))).status, 502);
  forgetBot();
  gh.answer = (method, path) => (path === "/user" ? new Response("{}", { status: 500 }) : undefined);
  assert.equal((await reply(n, { request_id })).status, 502);
  assert.equal(gh.commentsOf(n).length, 2);
  assert.deepEqual([(await get(`/issues/${n}`)).status, (await get(`/issues/${n}/comments`)).status], [502, 502]);
  assert.equal((await reply(n)).status, 502);
  gh.answer = () => undefined;
  assert.equal((await reply(n, { request_id })).status, 200);
  assert.equal(gh.commentsOf(n).length, 2);
  assert.equal((await get(`/issues/${n}/comments`)).json.comments[0].author, "user");
});

const PROBLEM = { kind: "problem", reason: "andruna", andruna_version: "0.1.0", windows_version: "10", architecture: "X64", description: "It does not start" };
const CRASH = { kind: "crash", reason: "exception", package: "a.b", andruna_version: "0.1.0", windows_version: "10", architecture: "X64", crash: "java.lang.IllegalStateException: x" };

/** GitHub does what it is asked, and its answer to a POST is lost. */
async function losingAnswers(work) {
  const real = globalThis.fetch;
  globalThis.fetch = async (url, init) => {
    const r = await real(url, init);
    if (init.method === "POST") {
      throw new Error("the connection was cut");
    }
    return r;
  };
  try {
    return await work();
  } finally {
    globalThis.fetch = real;
  }
}

test("a report whose answer was lost is filed once, as an issue and as a comment", async () => {
  const mine = { ...PROBLEM, reporter: sha256("one"), request_id: id() };
  assert.equal((await losingAnswers(() => call("POST", "/report", mine))).status, 502);
  assert.equal(gh.issues.size, 1);
  const again = await call("POST", "/report", mine);
  assert.deepEqual([again.status, again.json.duplicate, gh.issues.size], [200, false, 1]);
  // The app did not get the answer: the same one again, and nothing new.
  assert.deepEqual((await call("POST", "/report", mine)).json, again.json);
  assert.equal(gh.issues.size, 1);

  await call("POST", "/report", { ...CRASH, reporter: sha256("first"), request_id: id() });
  ip = "203.0.113.10";
  const second = { ...CRASH, reporter: sha256("second"), request_id: id() };
  assert.equal((await losingAnswers(() => call("POST", "/report", second))).status, 502);
  const found = await call("POST", "/report", second);
  assert.deepEqual([found.status, found.json.duplicate, found.json.follow.comments], [200, true, 1]);
  assert.equal(gh.commentsOf(found.json.issue).length, 1);
  assert.equal(found.json.follow.comment, gh.commentsOf(found.json.issue)[0].id);
});

test("a report GitHub never got is filed by the next try, and one it refused is not counted", async () => {
  const mine = { ...CRASH, reporter: sha256("one"), request_id: id() };
  gh.answer = (method) => (method === "POST" ? new Response("{}", { status: 502 }) : undefined);
  assert.equal((await call("POST", "/report", mine)).status, 502);
  // Not known, and GitHub does not say: nothing is filed on a guess.
  gh.answer = (method, path) => (method === "GET" && path === "/issues" ? new Response("{}", { status: 500 }) : undefined);
  assert.equal((await call("POST", "/report", mine)).status, 502);
  assert.equal(gh.issues.size, 0);
  gh.answer = () => undefined;
  assert.equal((await call("POST", "/report", mine)).status, 201);

  ip = "203.0.113.10";
  gh.answer = (method) => (method === "POST" ? new Response("{}", { status: 422 }) : undefined);
  for (const fields of [{}, { reporter: sha256("two"), request_id: id() }]) {
    assert.equal((await call("POST", "/report", { ...CRASH, package: "c.d", ...fields })).status, 502);
  }
  gh.answer = () => undefined;
  assert.equal((await call("POST", "/report", { ...CRASH, package: "c.d" })).status, 201);
});

test("the same report twice at once is one issue, and the public hash alone gives nobody its tickets", async () => {
  const mine = { ...PROBLEM, reporter: sha256("one"), request_id: id() };
  const both = await Promise.all([call("POST", "/report", mine), call("POST", "/report", mine)]);
  // The other one waits its turn, or gets the same answer.
  assert.equal(gh.issues.size, 1);
  assert.equal(both.filter((r) => r.status === 201).length, 1);
  assert.ok(both.some((r) => [200, 409].includes(r.status)));
  for (const request_id of [undefined, id()]) {
    const stranger = await call("POST", "/report", { ...mine, request_id });
    assert.deepEqual([stranger.status, stranger.json.error, gh.issues.size], [409, "already_sent", 1]);
  }
  assert.equal((await call("POST", "/report", { ...mine, request_id: "x" })).json.error, "invalid_request_id");
});

test("a full Hebrew log is taken from the versions that write every letter as six characters", async () => {
  const escaped = (v) => JSON.stringify(v).replace(/[\u0080-\uffff]/g, (c) => `\\u${c.charCodeAt(0).toString(16).padStart(4, "0")}`);
  const body = escaped({ ...CRASH, crash: "\u05d0".repeat(4000), description: "\u05d1".repeat(2000), log: "\u05d2".repeat(50_000) });
  assert.ok(body.length > 330_000 && body.length < MAX_BODY_BYTES);
  const r = await worker.fetch(new Request("https://worker.invalid/report", { method: "POST", headers: { "X-Report-Key": "k", "CF-Connecting-IP": ip }, body }), env, {});
  assert.equal(r.status, 201);
});

test("the logs of the worker keep no request: no address, no ticket", () => {
  const toml = readFileSync(new URL("../wrangler.toml", import.meta.url), "utf8");
  assert.match(toml, /\[observability\.logs\][^[]*\ninvocation_logs = false/);
});
