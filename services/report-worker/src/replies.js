// Pure functions for replies sent from the program (ADR 0266): what one may
// be, how it stands in the issue, and the proof that it is the reporter's.

import { advice } from "./advice.js";
import { proseText, stripControl } from "./report.js";

export const MAX_REPLY = 2000;
const ID = /^[0-9a-f]{32}$/;
const SECRET = /^[0-9a-f]{64}$/;
const REPORTER = /^<!-- andruna-reporter:([0-9a-f]{64}) -->$/;
const REPLY = /^<!-- andruna-reply:([0-9a-f]{32})( reporter)? -->$/;
const HEADER = "**Andruna user**";

/** The hash of the secret the program keeps for a report: `""` when none was sent, null when malformed. */
export function reporterHash(input) {
  const v = input?.reporter;
  return v === undefined || v === null ? "" : typeof v === "string" && SECRET.test(v) ? v : null;
}

/** The name a report's sends share: `""` when none was sent, null when malformed. Unlike the hash it never becomes public. */
export function requestId(input) {
  const v = input?.request_id;
  return v === undefined || v === null ? "" : typeof v === "string" && ID.test(v) ? v : null;
}

/**
 * The hidden line that keeps the hash with the report itself. The secret is
 * 256 random bits made for this one report, so its hash gives nothing away.
 */
export function reporterMarker(hash) {
  return `<!-- andruna-reporter:${hash} -->`;
}

/**
 * The hash a report of ours carries. Only its first two lines count: they
 * are written by this worker, what follows may be the user's.
 */
export function reporterOf(body) {
  for (const line of String(body ?? "").split("\n", 2)) {
    const m = REPORTER.exec(line.trim());
    if (m) {
      return m[1];
    }
  }
  return null;
}

/** Checks a reply: `{ ok: true, reply }` or `{ ok: false, error }`. */
export function validateReply(input) {
  if (input === null || typeof input !== "object" || Array.isArray(input)) {
    return { ok: false, error: "bad_json" };
  }
  if (typeof input.request_id !== "string" || !ID.test(input.request_id)) {
    return { ok: false, error: "invalid_request_id" };
  }
  if (typeof input.text !== "string") {
    return { ok: false, error: "invalid_text" };
  }
  const text = cleanText(input.text);
  if (text.length === 0) {
    return { ok: false, error: "text_empty" };
  }
  if (text.length > MAX_REPLY) {
    return { ok: false, error: "text_too_long" };
  }
  if (advice(text)) {
    return { ok: false, error: "text_not_allowed" };
  }
  const secret = input.secret ?? "";
  if (secret !== "" && (typeof secret !== "string" || !SECRET.test(secret))) {
    return { ok: false, error: "invalid_secret" };
  }
  const comment = input.comment ?? 0;
  if (!Number.isSafeInteger(comment) || comment < 0) {
    return { ok: false, error: "invalid_comment" };
  }
  return { ok: true, reply: { id: input.request_id, text, secret, comment } };
}

/** Control characters, isolates and invisible characters gone; an invisible text is an empty one. */
function cleanText(text) {
  const clean = stripControl(text).replace(/[\u2066-\u2069\u2028\u2029\uFEFF]/g, "").trim();
  return /[^\s\p{Cf}\p{M}]/u.test(clean) ? clean : "";
}

export function replyMarker(mark, reporter) {
  return `<!-- andruna-reply:${mark}${reporter ? " reporter" : ""} -->`;
}

/**
 * The comment: who speaks is said by the worker, above the quote that holds
 * every line of the user's text. `reporter`: "" (not proven), "opened" (the
 * report is theirs) or "joined" (they reported the same crash).
 */
export function replyBody(text, mark, reporter) {
  const who = { opened: " (who sent this report)", joined: " (who reported this too)" }[reporter] ?? "";
  return [replyMarker(mark, Boolean(reporter)), `${HEADER}${who} wrote from the Andruna app:`, "", proseText(text).replace(/\$/g, "<span>$</span>")].join("\n");
}

/** Our own reply read back: `{ mark, reporter, text }`, with the text as the user's quote without its frame; else null. */
export function parseReply(body) {
  const lines = String(body ?? "").split("\n");
  const m = REPLY.exec(lines[0].trim());
  if (!m || !lines[1]?.startsWith(HEADER)) {
    return null;
  }
  const text = lines.slice(3).map((l) => l.replace(/^> ?/, "")).join("\n").replaceAll("<span>$</span>", "$");
  return { mark: m[1], reporter: Boolean(m[2]), text };
}
