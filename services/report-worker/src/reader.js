// Pure functions for reading the public issues (ADR 0266): the search the
// program may ask for, and what of GitHub's answers is passed on.

import { hasFrom, stripMarkers } from "./shape.js";
import { parseReply } from "./replies.js";

export const PAGE = 20;
export const COMMENTS_PAGE = 30;
export const ACTIVITY_PAGE = 100;
/** GitHub's search gives 1,000 results at most. */
export const MAX_PAGE = 1000 / PAGE;
export const MAX_ACTIVITY_PAGE = 5;
const MAX_TERMS = 8;
const MAX_QUERY = 100;

/** A page number from an address: 1 when absent, null when it is none. */
export function pageOf(text, max) {
  if (text === null) {
    return 1;
  }
  const n = /^\d{1,3}$/.test(text) ? Number(text) : 0;
  return n >= 1 && n <= max ? n : null;
}

/**
 * GitHub's search for issues of this repository. Every word of the user is
 * quoted, so none can be a qualifier that searches elsewhere.
 */
export function searchQuery(repo, state, text) {
  const words = String(text ?? "")
    .slice(0, MAX_QUERY)
    .split(/[^\p{L}\p{N}._-]+/u)
    .filter((w) => /[\p{L}\p{N}]/u.test(w))
    .slice(0, MAX_TERMS);
  return [`repo:${repo}`, "is:issue", "-label:installer-source", ...(state === "all" ? [] : [`state:${state}`]), ...words.map((w) => `"${w}"`)].join(" ");
}

/** Whether the program may reply: a report sent from it, not locked, and not one of the automatic lists of ADR 0174. */
export function isReport(issue) {
  return !issue.pull_request && hasFrom(issue, "from-app") && !hasFrom(issue, "installer-source");
}

/** An issue as the lists show it. */
export function issueRow(issue) {
  return {
    number: issue.number,
    title: String(issue.title ?? ""),
    state: issue.state === "closed" ? "closed" : "open",
    reason: issue.state_reason ?? null,
    comments: issue.comments ?? 0,
    created: issue.created_at,
    updated: issue.updated_at,
    from_app: isReport(issue),
  };
}

/** One issue with its text. `bot`: the account this worker writes as. */
export function wholeIssue(issue, bot) {
  return {
    ...issueRow(issue),
    url: issue.html_url,
    locked: Boolean(issue.locked),
    can_reply: isReport(issue) && !issue.locked,
    ...author(issue, bot, isReport(issue)),
    body: stripMarkers(issue.body),
  };
}

export function commentRow(comment, bot) {
  const reply = isBot(comment.user, bot) ? parseReply(comment.body) : null;
  const text = stripMarkers(comment.body);
  const report = isBot(comment.user, bot) && text.startsWith("_Sent from the Andruna app.");
  return {
    id: comment.id,
    created: comment.created_at,
    ...author(comment, bot, Boolean(reply) || report),
    reporter: reply?.reporter ?? false,
    body: reply ? reply.text : text,
  };
}

function isBot(user, bot) {
  return Boolean(bot) && user?.login === bot;
}

/**
 * Who wrote it: `user` (through the program), `developer` or `other` with
 * their GitHub name. A marker proves nothing by itself, since anyone can
 * write one in a comment of their own.
 */
function author(item, bot, throughApp) {
  if (throughApp && isBot(item.user, bot)) {
    return { author: "user", name: null };
  }
  const developer = ["OWNER", "MEMBER", "COLLABORATOR"].includes(item.author_association);
  return { author: developer ? "developer" : "other", name: item.user?.login ?? null };
}

/**
 * The issues that changed last, one answer for everybody: the program looks
 * for the ones it follows by itself, so nobody learns which these are.
 * `oldest` says how far back the page goes.
 */
export function activityPage(issues) {
  return {
    issues: issues
      .filter((i) => !i.pull_request && !hasFrom(i, "installer-source"))
      .map((i) => ({ number: i.number, title: String(i.title ?? ""), state: i.state === "closed" ? "closed" : "open", comments: i.comments ?? 0, updated: i.updated_at })),
    oldest: issues.length > 0 ? issues[issues.length - 1].updated_at : null,
    more: issues.length === ACTIVITY_PAGE,
  };
}
