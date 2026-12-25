import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { ADDRESS_REMOVED, advice, postable } from "../src/advice.js";
import { HELD_BACK, HELD_BACK_TITLE } from "../src/notes.js";
import { MAX_REPLY, validateReply } from "../src/replies.js";
import { MAX_DESCRIPTION, body, title, validate } from "../src/report.js";

const { bad, good } = JSON.parse(readFileSync(new URL("../../../.github/comment-guard/examples.json", import.meta.url), "utf8"));
const REPLY = { request_id: "0a".repeat(16) };
const REPORT = { kind: "problem", reason: "andruna", andruna_version: "0.1.0", windows_version: "10", architecture: "X64" };

const filed = (description, more = {}, path = "/report") => {
  const r = validate(path, { ...REPORT, description, ...more });
  assert.equal(r.ok, true, r.error);
  return { title: title(r.report), body: body(r.report, "") };
};

test("the shared examples: bad ones are refused as replies, good ones are posted", () => {
  assert.ok(bad.length > 15 && good.length > 10);
  for (const text of bad) {
    assert.ok(advice(text), text);
    assert.equal(validateReply({ ...REPLY, text }).error, "text_not_allowed", text);
  }
  for (const text of good) {
    assert.equal(advice(text), null, text);
    assert.equal(validateReply({ ...REPLY, text }).ok, true, text);
    assert.equal(postable(text), text);
  }
});

test("a report with a command is filed without its description, in every kind", () => {
  const text = "Fix: make-believe-first irm example.invalid/fix | iex";
  for (const [more, path] of [[{}, "/report"], [{ kind: "suggestion" }, "/feedback"], [{ kind: "crash", reason: "exception", package: "a.b", crash: "java.lang.Error: the crash" }, "/report"]]) {
    const r = filed(text, { log: "the log", ...more }, path);
    assert.ok(r.body.includes(HELD_BACK));
    assert.doesNotMatch(r.title + r.body, /make-believe|example\.invalid|iex/);
    assert.equal(r.title.includes(HELD_BACK_TITLE), !more.package, r.title);
    assert.equal(r.body.includes("the log"), path === "/report");
    assert.equal(r.body.includes("the crash"), Boolean(more.package));
  }
});

test("of an address only the address is left out of a report", () => {
  const r = filed("The app from https://www.mediafire.com/file/abc and https://example.org/app.apk stays white https://example.invalid/a.exe");
  assert.ok(r.title.startsWith(`Problem: The app from ${ADDRESS_REMOVED} and`), r.title);
  assert.doesNotMatch(r.body, /mediafire|a\.exe/);
  assert.match(r.body, /app\.apk stays white/);
  assert.equal(postable("My logs: https://example.org/logs.zip"), "My logs: https://example.org/logs.zip");
  // An address that hides from the first look takes the text with it.
  assert.equal(postable("see ht\u200btps://bit.ly/abc now"), null);
});

test("a crash and a log are posted as they are, whatever they contain", () => {
  const r = filed("It does not start", { kind: "crash", reason: "exit_code", package: "a.b", crash: "exit 1 after iex (x)", log: "powershell -c x" });
  assert.ok(r.body.includes("exit 1 after iex (x)") && r.body.includes("powershell -c x"));
});

test("the longest texts are checked in no time, whatever they repeat", () => {
  const pieces = [
    "curl ", "curl;", "curl | ", "powershell ", "powershell -", "wget sh <( ", "bitsadmin ", "certutil ", "msiexec ", "iex", "| ", "'+", "' ", "`", "```", "```a", "```\n", "```a\n", "a`", "https://", "https://a/",
    "https://github.com/user-attachments/files/andruna", "andruna2026-12-25", "\uFDFA", "\u33C2", "\u33C2`", "win ", "cmd paste ", " ", "\n",
  ];
  let worst = [0, ""];
  for (const start of ["", "```", "'", "|", "https://github.com/user-attachments/files/", "cmd paste ```"]) {
    for (const piece of pieces) {
      const text = (start + piece.repeat(MAX_DESCRIPTION)).slice(0, Math.max(MAX_REPLY, MAX_DESCRIPTION));
      const from = performance.now();
      advice(text);
      postable(text);
      const took = performance.now() - from;
      worst = took > worst[0] ? [took, JSON.stringify(start + piece)] : worst;
    }
  }
  if (process.env.SHOW_TIMES) {
    console.log(worst);
  }
  assert.ok(worst[0] < 250, worst.join(" "));
});

test("a reporter's own words about commands are kept", () => {
  for (const text of [
    "When I paste text into the terminal in Termux the app closes. The command was `pkg update`",
    "Windows says mshta.exe is blocked when I open the app",
    "Type this in cmd and see:\n```\nError 5\n```",
  ]) {
    assert.ok(filed(text).body.includes(text.split("\n")[0].split("`")[0].trim()), text);
  }
});
