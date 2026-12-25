// Pure functions of the report worker: validation, sanitizing, the
// deduplication marker and the issue text. No I/O here, so that
// `node --test` covers them without a network or a Workers runtime.

import { postable } from "./advice.js";
import { HELD_BACK, HELD_BACK_TITLE } from "./notes.js";

/** Kinds each endpoint takes. */
export const KINDS = {
  "/report": ["crash", "problem"],
  "/feedback": ["suggestion"],
};

/**
 * What a report is about. A crash says how the app ended (a Java
 * exception, a native fault, an exit code); a problem or a suggestion says
 * whether it is about one app or about Andruna itself.
 */
export const REASONS = {
  crash: ["exception", "native_crash", "exit_code"],
  problem: ["app", "andruna"],
  suggestion: ["app", "andruna"],
};

export const ARCHITECTURES = ["X64", "Arm64", "X86", "Arm"];
export const LANGUAGES = ["en", "he"];

/**
 * Room for the longest texts with every character written as `\uXXXX`, six
 * bytes each, as the first versions of the app send Hebrew.
 */
export const MAX_BODY_BYTES = 384 * 1024;
export const MAX_DESCRIPTION = 2000;
export const MAX_CRASH = 4000;
export const MAX_LOG = 50000;
/** GitHub refuses issue and comment bodies longer than 65,536 characters. */
export const MAX_ISSUE_BODY = 65000;
export const MIN_DESCRIPTION = 10;

export const LABELS = {
  crash: ["bug", "from-app"],
  problem: ["bug", "from-app"],
  suggestion: ["enhancement", "from-app"],
};

export const PACKAGE = /^[A-Za-z][A-Za-z0-9_]*(\.[A-Za-z][A-Za-z0-9_]*)+$/;
export const VERSION = /^[0-9A-Za-z.+-]{1,40}$/;
const WINDOWS_VERSION = /^[0-9.]{1,40}$/;
const ZWSP = "​";

/** Removes control characters (keeping line feeds and tabs) and normalizes line ends. */
export function stripControl(text) {
  return String(text)
    .replace(/\r\n?/g, "\n")
    .replace(/[\u0000-\u0008\u000B-\u001F\u007F-\u009F‪-‮]/g, "");
}

/** Keeps the last `max` characters of `text`, from a line start when one is near. */
export function keepNewest(text, max) {
  if (text.length <= max) {
    return text;
  }

  let cut = text.slice(text.length - max);
  const nl = cut.indexOf("\n");
  if (nl >= 0 && nl < 1000) {
    cut = cut.slice(nl + 1);
  }

  return cut;
}

/**
 * Text that goes into a code block: control characters removed, `@` and
 * runs of three or more backticks or tildes broken with a zero-width space
 * so that no line can close the block it is in.
 */
export function codeText(text) {
  return stripControl(text)
    .replace(/@/g, "@" + ZWSP)
    .replace(/`{3,}|~{3,}/g, (run) => run.split("").join(ZWSP));
}

/**
 * User prose rendered as Markdown, made inert: Markdown and HTML
 * characters are escaped, mentions (`@name`), issue references (`#12`)
 * and autolinks (`https://`, `www.`) are broken with a zero-width space,
 * so the text cannot notify anyone, link anywhere or change the page.
 */
export function proseText(text) {
  return stripControl(text)
    .replace(/[\\`*_[\]{}()!|~>+-]/g, (c) => "\\" + c)
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/@/g, "@" + ZWSP)
    .replace(/#/g, "#" + ZWSP)
    // GitHub reads GH-12 as #12 (its hyphen is escaped by now).
    .replace(/\b(GH)(?=\\-\d)/gi, "$1" + ZWSP)
    .replace(/(https?|ftp|file|mailto)(:)/gi, "$1" + ZWSP + "$2")
    .replace(/www\./gi, (w) => w.slice(0, 3) + ZWSP + ".")
    .split("\n")
    .map((line) => "> " + line)
    .join("\n");
}

/** A one-line title piece from user text: no mentions, no references, at most `max` characters. */
export function titleText(text, max = 70) {
  const line = stripControl(text).split("\n").map((l) => l.trim()).find((l) => l.length > 0) ?? "";
  const short = line.length > max ? line.slice(0, max - 3).trimEnd() + "..." : line;
  return short.replace(/@/g, "@" + ZWSP).replace(/#/g, "#" + ZWSP);
}

/**
 * Checks and cleans a request. Returns `{ ok: true, report }` or
 * `{ ok: false, error }` with a short machine-readable error.
 */
export function validate(path, input) {
  if (input === null || typeof input !== "object" || Array.isArray(input)) {
    return { ok: false, error: "bad_json" };
  }

  const kinds = KINDS[path];
  if (!kinds) {
    return { ok: false, error: "not_found" };
  }

  const str = (v) => (typeof v === "string" ? v : v === undefined || v === null ? "" : null);
  const fields = {};
  for (const name of ["kind", "reason", "package", "andruna_version", "windows_version", "architecture", "language", "description", "crash", "log"]) {
    const v = str(input[name]);
    if (v === null) {
      return { ok: false, error: `invalid_${name}` };
    }
    fields[name] = v;
  }

  if (!kinds.includes(fields.kind)) {
    return { ok: false, error: "invalid_kind" };
  }
  if (!REASONS[fields.kind].includes(fields.reason)) {
    return { ok: false, error: "invalid_reason" };
  }

  const pkg = fields.package.trim();
  if (pkg.length > 0 && (pkg.length > 255 || !PACKAGE.test(pkg))) {
    return { ok: false, error: "invalid_package" };
  }
  if ((fields.kind === "crash" || fields.reason === "app") && pkg.length === 0) {
    return { ok: false, error: "invalid_package" };
  }

  if (!VERSION.test(fields.andruna_version)) {
    return { ok: false, error: "invalid_andruna_version" };
  }
  if (!WINDOWS_VERSION.test(fields.windows_version)) {
    return { ok: false, error: "invalid_windows_version" };
  }
  if (!ARCHITECTURES.includes(fields.architecture)) {
    return { ok: false, error: "invalid_architecture" };
  }
  const language = fields.language === "" ? "en" : fields.language;
  if (!LANGUAGES.includes(language)) {
    return { ok: false, error: "invalid_language" };
  }

  const description = stripControl(fields.description).trim();
  if (description.length > MAX_DESCRIPTION) {
    return { ok: false, error: "description_too_long" };
  }
  if (fields.kind !== "crash" && description.length < MIN_DESCRIPTION) {
    return { ok: false, error: "description_too_short" };
  }

  // Checked before it is made inert. The report is never refused for it: a
  // real reporter would lose the crash and the log with it.
  const shown = postable(description);

  const crash = stripControl(fields.crash).trim().slice(0, MAX_CRASH);
  if (fields.kind === "crash" && crash.length === 0) {
    return { ok: false, error: "invalid_crash" };
  }

  const log = fields.kind === "suggestion" ? "" : keepNewest(stripControl(fields.log), MAX_LOG).trimEnd();

  return {
    ok: true,
    report: {
      kind: fields.kind,
      reason: fields.reason,
      package: pkg,
      andrunaVersion: fields.andruna_version,
      windowsVersion: fields.windows_version,
      architecture: fields.architecture,
      language,
      description: shown ?? "",
      heldBack: shown === null,
      crash: fields.kind === "suggestion" ? "" : crash,
      log,
    },
  };
}

/**
 * What identifies a crash: the exception type, else the top stack frames,
 * else the exit code. Empty when the report is no crash or none is found.
 */
export function signatureSource(report) {
  if (report.kind !== "crash") {
    return "";
  }

  const text = report.crash;
  const exception = text.match(/\b((?:[A-Za-z_$][\w$]*\.)+[A-Z][\w$]*(?:Exception|Error))\b/);
  const frames = text
    .split("\n")
    .map((l) => l.trim())
    .filter((l) => /^at\s/.test(l))
    .slice(0, 3)
    // Line numbers change between app versions; the method stays.
    .map((l) => l.replace(/\([^)]*\)$/, "").replace(/\s+/g, " "));
  const parts = [];
  if (exception) {
    parts.push(exception[1]);
  }
  parts.push(...frames);
  if (parts.length === 0) {
    const code = text.match(/\b0x[0-9A-Fa-f]{8}\b/);
    if (code) {
      parts.push(code[0].toUpperCase().replace("0X", "0x"));
    } else {
      parts.push(report.reason);
    }
  }

  return parts.join("|");
}

/** The first 12 hex digits of the SHA-256 of `source`. */
export async function signature(source) {
  const bytes = new TextEncoder().encode(source);
  const digest = await crypto.subtle.digest("SHA-256", bytes);
  return Array.from(new Uint8Array(digest).slice(0, 6), (b) => b.toString(16).padStart(2, "0")).join("");
}

/** The hidden first line of an issue that deduplication looks for. */
export function marker(pkg, sig) {
  return `<!-- andruna-report:${pkg}:${sig} -->`;
}

/** True when `body` is an issue this worker opened for that marker (the marker is its first line). */
export function hasMarker(body, mark) {
  return typeof body === "string" && body.split("\n", 1)[0].trim() === mark;
}

export function title(report) {
  const about = report.heldBack ? HELD_BACK_TITLE : titleText(report.description);
  switch (report.kind) {
    case "crash": {
      const exception = signatureSource(report).split("|")[0];
      const what = /Exception|Error/.test(exception) ? ` (${exception.split(".").pop()})` : "";
      return `Crash: ${report.package}${what}`;
    }
    case "problem":
      return `Problem${report.package ? ` with ${report.package}` : ""}: ${about}`;
    default:
      return `Suggestion: ${about}`;
  }
}

function environment(report) {
  const rows = [
    ["Andruna", report.andrunaVersion],
    ["Windows", report.windowsVersion],
    ["Processor", report.architecture],
    ["App language", report.language],
  ];
  if (report.package) {
    rows.push(["App", "`" + report.package + "`"]);
  }
  rows.push(["Kind", `${report.kind} (${report.reason})`]);
  return ["| | |", "| --- | --- |", ...rows.map(([k, v]) => `| ${k} | ${v} |`)].join("\n");
}

/**
 * The text of a new issue, or of a comment on an existing one (without the
 * marker). The log loses its oldest lines until the text fits `max`, by
 * default GitHub's limit.
 */
export function body(report, mark, max = MAX_ISSUE_BODY) {
  const build = (log) => {
    const parts = [];
    if (mark) {
      parts.push(mark);
    }
    parts.push("_Sent from the Andruna app. The text was written by the user; personal data was replaced before sending._", "");
    const heading = report.kind === "suggestion" ? "### Suggestion" : "### What happened";
    parts.push(heading, "", report.heldBack ? HELD_BACK : report.description ? proseText(report.description) : "_No description._", "");
    parts.push("### Environment", "", environment(report), "");
    if (report.crash) {
      parts.push("### Crash", "", "```", codeText(report.crash), "```", "");
    }
    if (log) {
      const lines = log.split("\n").length;
      parts.push("<details>", `<summary>Log (the newest ${lines} lines)</summary>`, "", "```", codeText(log), "```", "", "</details>", "");
    }
    return parts.join("\n");
  };

  let log = report.log;
  let text = build(log);
  while (text.length > max && log.length > 0) {
    log = keepNewest(log, Math.max(0, log.length - (text.length - max) - 1000));
    text = build(log);
  }
  return text;
}

/** The rate limit keys a valid report counts against, with their hourly limits. */
export function rateLimits(ip, report) {
  return [
    { key: `ip/${ip}`, limit: 5 },
    { key: `ip/${ip}/${report.kind}/${report.package || "-"}/${report.reason}`, limit: report.kind === "crash" ? 1 : 2 },
  ];
}
