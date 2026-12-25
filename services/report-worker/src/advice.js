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
  /\b(iex|invoke-expression)\b\s*[(\s$&"']/,
  /\|\s*(iex|invoke-expression)\b/,
  /\b(irm|iwr|invoke-restmethod|invoke-webrequest)\b\s+\S/,
  /\bdownload(string|file|data)\s*\(/,
  /\bstart-bitstransfer\b|\bbitsadmin\b[^\n]{0,80}\/transfer/,
  /\bfrombase64string\b/,
  /\b(powershell|pwsh)(\.exe)?\b[^\n]{0,120}\s-(e|ec|en|enc|encodedcommand|c|command|w|windowstyle)\b/,
  // Windows programs that run remote code.
  /\bmshta(\.exe)?\s+\S|\bcertutil\b[^\n]{0,80}-(urlcache|decode)/,
  /\b(regsvr32|rundll32|msiexec|wscript|cscript)(\.exe)?\b[^\n]{0,80}https?:/,
  // A download given to a shell or an interpreter.
  /\b(curl|wget)\b[^\n|]{0,300}\|\s*(sudo\s+)?(ba|z|da)?sh\b/,
  /\b(curl|wget)\b[^\n|]{0,300}\|\s*(sudo\s+)?(python3?|perl|node|cmd|powershell)\b/,
  /\b(ba|z)?sh\s+(-c\s+)?[$<]\(\s*(curl|wget)\b/,
  /\b(curl|bitsadmin)(\.exe)?\b[^\n]{0,200}(&&?|;)\s*(start|call|cmd|\.\\|%)/,
];
// "Open PowerShell and paste this", in the languages of the reports.
const SHELL = /powershell|pwsh|command prompt|terminal|cmd|win\s*\+\s*[rx]|run dialog|שורת הפקודה|מסוף|טרמינל/;
const PASTE = /paste|execute|run (this|the following|it)|type (this|the following)|הדביקו?|תדביקו?|להדביק|הריצו|תריצו?|להריץ/;
// The lookahead only saves time: the name of the language ends in one place.
const FENCE = /```[ \t]*([\w+-]*)(?![\w+-])[^\n]*\n([^]*?)(?:```|$)/g;
const SHELL_FENCES = new Set(["powershell", "ps1", "ps", "pwsh", "cmd", "bat", "batch", "shell", "sh", "bash", "console"]);

const URLS = /https?:\/\/([^\s/<>()[\]"']+)([^\s<>()[\]"']*)/gi;
const SHORTENERS = [
  "bit.ly", "tinyurl.com", "t.co", "goo.gl", "is.gd", "v.gd", "cutt.ly", "rb.gy", "shorturl.at",
  "rebrand.ly", "ow.ly", "t.ly", "tiny.cc", "s.id", "did.li",
];
const FILE_HOSTS = ["mediafire.com", "mega.nz", "gofile.io", "anonfiles.com", "workupload.com", "pixeldrain.com", "files.fm"];
const PROGRAMS = /\.(exe|msi|msix|bat|cmd|ps1|vbs|vbe|js|jse|wsf|hta|scr|lnk|iso|img|reg|jar|dll)$/;
const ARCHIVES = /\.(zip|rar|7z|tar|gz|tgz|xz|cab)$/;
// The names Andruna gives the problem reports it saves, in both languages.
const OWN_REPORT = /andruna.*\d{4}-\d{2}-\d{2}.*\.zip$/;
const PROJECT = "/abaye123/andruna/";

/**
 * Undoes what hides a command from a pattern: look-alike characters,
 * invisible ones, PowerShell's and cmd's escapes, and split strings.
 */
export function normalize(text) {
  return text
    .normalize("NFKC")
    .replace(/\p{Cf}/gu, "")
    .replace(/['"]\s*\+\s*['"]/g, "")
    .replace(/(?<=[\p{L}\p{N}_])[`^](?=[\p{L}\p{N}_])/gu, "")
    .toLowerCase();
}

const isHost = (host, names) => names.some((n) => host === n || host.endsWith(`.${n}`));

function asksToRun(plain) {
  if (COMMANDS.some((p) => p.test(plain))) {
    return true;
  }
  if (!SHELL.test(plain) || !PASTE.test(plain)) {
    return false;
  }
  return [...plain.matchAll(FENCE)].some(([, language, inside]) => {
    const code = inside.trim();
    return code && (SHELL_FENCES.has(language) || code.split("\n").length <= 3);
  });
}

/** Why an address (its host and the rest, normalized) is refused, or null. */
function badAddress(authority, rest, archives) {
  const host = authority.split("@").at(-1).split(":")[0].replace(/^www\./, "");
  const path = rest.split("?")[0].split("#")[0].replace(/[.,;:!]+$/, "");
  if (isHost(host, SHORTENERS)) {
    return "link";
  }
  if (host === "github.com" && path.startsWith(PROJECT)) {
    return null;
  }
  if (isHost(host, FILE_HOSTS) || PROGRAMS.test(path)) {
    return "download";
  }
  if (archives || !ARCHIVES.test(path)) {
    return null;
  }
  return host === "github.com" && path.startsWith("/user-attachments/files/") && OWN_REPORT.test(path) ? null : "download";
}

/**
 * Why this text is not posted: "command", "link" (an address that hides
 * where it leads), "download", or null. `archives`: whether it may name an
 * archive, as whoever reports a problem may.
 */
export function advice(text, archives = false) {
  const plain = normalize(text);
  if (asksToRun(plain)) {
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
