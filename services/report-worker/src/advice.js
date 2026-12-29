// Finds text that asks people to run a command or to download a program
// (ADR 0266). What users send through the app is posted by the maintainer's
// account, so on GitHub such advice would look like his. Pure functions.
//
// The same rules as .github/comment-guard/guard.py, which checks what
// strangers write on GitHub. Both are tested with the texts in
// .github/comment-guard/examples.json: change the rules together.

// Matched on the text of normalize().
const COMMANDS = [
  // PowerShell that runs what it downloads, or hides what it runs.
  /\b(iex|invoke-expression)\b\s*([$&"']|\(\s*([$&"'(\[]|irm\b|iwr\b|curl\b|wget\b|invoke-|new-object\b))/,
  /\|\s*(iex|invoke-expression)\b/,
  /\b(irm|iwr|invoke-restmethod|invoke-webrequest)\s+(-\w+\s+)*["'(]*(\$|https?:|[\w-]+\.[\w-]+)/,
  /\bdownload(string|file|data)\s*\(\s*["'$(]/,
  /\bstart-bitstransfer\b|\bbitsadmin\b[^\n]{0,80}\/transfer/,
  /::\s*frombase64string\b/,
  /\b(powershell|pwsh)(\.exe)?\b[^\n]{0,120}\s-((e|ec|en|enc|encodedcommand)\s|(w|windowstyle)\s+(h|hidden|1)\b)/,
  // Windows programs that run remote code.
  /\bmshta(\.exe)?\s+["']?(https?:|javascript:|vbscript:|\\\\|[\w-]+(\.[\w-]+)+\/)|\bcertutil\b[^\n]{0,80}-(urlcache|decode)/,
  /\b(regsvr32|rundll32|msiexec|wscript|cscript)(\.exe)?\b[^\n]{0,80}https?:/,
  // A download given to a shell or an interpreter.
  /\b(curl|wget)\b[^\n|]{0,300}\|\s*(sudo\s+)?(ba|z|da)?sh\b/,
  /\b(curl|wget)\b[^\n|]{0,300}\|\s*(sudo\s+)?(python3?|perl|node|cmd|powershell)\b/,
  /\b(ba|z)?sh\s+(-c\s+)?[$<]\(\s*(curl|wget)\b/,
  /\b(curl|bitsadmin)(\.exe)?\b[^\n]{0,200}(&&?|;)\s*(start|call|cmd|\.\\|%)/,
];
// "Open PowerShell and paste this", in the languages of the reports.
const SHELL = /powershell|pwsh|command prompt|terminal|cmd|win\s*\+\s*[rx]|run dialog|שורת הפקודה|מסוף|טרמינל/;
const PASTE = /paste|(execute|run|type|enter) (this|the following)|הדביקו|תדביקו?|הריצו|תריצו?|העתיקו/;
// The lookahead only saves time: the name of the language ends in one place.
const FENCE = /(?:```|~~~)[ \t]*([\w+-]*)(?![\w+-])[^\n]*\n([^]*?)(?:```|~~~|$)/g;
const INLINE = /`[^`\n]{4,}`/;
const SHELL_FENCES = new Set(["powershell", "ps1", "ps", "pwsh", "cmd", "bat", "batch", "shell", "sh", "bash", "console"]);

const URLS = /https?:\/\/([^\s/<>()[\]"']+)([^\s<>()[\]"']*)/gi;
const SHORTENERS = [
  "bit.ly", "tinyurl.com", "t.co", "goo.gl", "is.gd", "v.gd", "cutt.ly", "rb.gy", "shorturl.at",
  "rebrand.ly", "ow.ly", "t.ly", "tiny.cc", "s.id", "did.li",
];
const FILE_HOSTS = ["mediafire.com", "mega.nz", "gofile.io", "anonfiles.com", "workupload.com", "pixeldrain.com", "files.fm"];
const PROGRAMS = /\.(exe|msi|msix|bat|cmd|ps1|vbs|vbe|jse|wsf|hta|scr|lnk|iso|img|reg|jar)$/;
const ARCHIVES = /\.(zip|rar|7z|tar|gz|tgz|xz|cab|apk|apks|xapk|apkm)$/;
// The names Andruna gives the problem reports it saves, in both languages.
const OWN_REPORT = /andruna[^/]*?\d{4}-\d{2}-\d{2}[^/]*\.zip$/;
const MAX_NAME = 150;
// Pages of this repository, and what only its maintainers publish; not its
// "raw" files, which can be those of anybody's pull request.
const PROJECT = /^\/abaye123\/andruna(\/(issues|pull|releases|blob|tree|wiki|commit|actions)\b|\/?$)/;
// Cyrillic letters that look like Latin ones.
const LOOKALIKES = new Map([..."аеорсухіјѕԁһ"].map((c, i) => [c, "aeopcyxijsdh"[i]]));

/** The character references Markdown reads: numbers, and the names a command could need. */
function unescapeReferences(text) {
  const names = { amp: "&", lt: "<", gt: ">", quot: '"', apos: "'", nbsp: " ", period: ".", colon: ":", sol: "/", lpar: "(", rpar: ")", dollar: "$", grave: "`", verbar: "|", vert: "|" };
  return text.replace(/&(?:#x([0-9a-f]{1,6})|#([0-9]{1,7})|([a-z]{2,8}));/gi, (all, hex, dec, name) => {
    if (name) {
      return names[name.toLowerCase()] ?? all;
    }
    const code = hex ? parseInt(hex, 16) : parseInt(dec, 10);
    return code > 0 && code <= 0x10ffff ? String.fromCodePoint(code) : all;
  });
}

function decoded(path) {
  try {
    return decodeURIComponent(path);
  } catch {
    return path.replace(/%2e/gi, ".");
  }
}

/**
 * Undoes what hides a command from a pattern: look-alike characters,
 * invisible ones, PowerShell's and cmd's escapes, and split strings.
 */
export function normalize(text) {
  return unescapeReferences(text)
    .normalize("NFKC")
    .replace(/\p{Cf}/gu, "")
    .replace(/['"]\s*\+\s*['"]/g, "")
    .replace(/(?<=[\p{L}\p{N}_])[`^](?=[\p{L}\p{N}_])/gu, "")
    .toLowerCase()
    .replace(/[\u0400-\u052f]/g, (c) => LOOKALIKES.get(c) ?? c);
}

const isHost = (host, names) => names.some((n) => host === n || host.endsWith(`.${n}`));

function asksToRun(plain, commandsOnly) {
  if (COMMANDS.some((p) => p.test(plain))) {
    return true;
  }
  if (commandsOnly || !SHELL.test(plain) || !PASTE.test(plain)) {
    return false;
  }
  return INLINE.test(plain) || [...plain.matchAll(FENCE)].some(([, language, inside]) => {
    const code = inside.trim();
    return code && (SHELL_FENCES.has(language) || code.split("\n").length <= 3);
  });
}

/** Why an address (its host and the rest, normalized) is refused, or null. */
function badAddress(authority, rest, archives) {
  const host = authority.split("@").at(-1).split(":")[0].replace(/^www\./, "");
  const path = decoded(rest.split("?")[0].split("#")[0]).replace(/[.,;:!*_`]+$/, "");
  if (isHost(host, SHORTENERS)) {
    return "link";
  }
  if (host === "github.com" && !path.includes("..") && PROJECT.test(path)) {
    return null;
  }
  if (host === "f-droid.org") {
    return null;
  }
  if (isHost(host, FILE_HOSTS) || PROGRAMS.test(path)) {
    return "download";
  }
  if (archives || !ARCHIVES.test(path)) {
    return null;
  }
  const name = path.split("/").at(-1);
  const attached = host === "github.com" && path.startsWith("/user-attachments/files/");
  return attached && name.length <= MAX_NAME && OWN_REPORT.test(name) ? null : "download";
}

/**
 * Why this text is not posted: "command", "link" (an address that hides
 * where it leads), "download", or null. `archives`: whether it may name an
 * archive, as whoever reports a problem may.
 */
export function advice(text, archives = false) {
  const plain = normalize(text);
  // A held back description is lost to the reporter, so only a command itself
  // is enough there, not words that sound like advice.
  if (asksToRun(plain, archives)) {
    return "command";
  }
  for (const [, host, rest] of plain.matchAll(URLS)) {
    const why = badAddress(host, rest, archives);
    if (why) {
      return why;
    }
  }
  return null;
}

export const ADDRESS_REMOVED = "(address removed)";

/**
 * What of a report's description is posted, or null when it is held back. A
 * real reporter may name the site an app came from: then only that address
 * is left out.
 */
export function postable(text) {
  if (!advice(text, true)) {
    return text;
  }
  const without = text.replace(URLS, (address, host, rest) => (badAddress(normalize(host), normalize(rest), true) ? ADDRESS_REMOVED : address));
  return advice(without, true) ? null : without;
}
