#!/usr/bin/env python3
"""Hides comments of strangers that ask people to run or download something.

Run by .github/workflows/comment-guard.yml for a new or edited comment or
issue. Everything it reads from the event is untrusted text: it is only
matched against patterns and never run, opened or fetched.

People with write access and those whose contributions were merged are not
checked. Reports sent from the Andruna app are written by the maintainer's
account, so they are not checked either.

A comment is hidden, not deleted: the maintainer can show it again. An issue
cannot be hidden, so its text is replaced; the old text stays in GitHub's
edit history. One warning per issue tells its readers what happened.
"""

import html
import json
import os
import re
import subprocess
import sys
import unicodedata
from urllib.parse import unquote

TRUSTED = {"OWNER", "MEMBER", "COLLABORATOR", "CONTRIBUTOR"}
MARK = "<!-- andruna-comment-guard -->"
WARNING = f"""{MARK}
A post here was hidden automatically: it asked to run a command or to download a file. **Do not run commands that a comment asks you to paste.** The Andruna project never asks for that. If you already ran one, disconnect the PC from the internet, scan it, and change your passwords from another device. If your post was hidden by mistake, the maintainer will show it again.

<div dir="rtl">

הודעה כאן הוסתרה אוטומטית, כי היא ביקשה להריץ פקודה או להוריד קובץ. **אל תריצו פקודות שתגובה מבקשת להדביק.** הפרויקט אף פעם לא מבקש את זה. מי שכבר הריץ: נתקו את המחשב מהאינטרנט, סרקו אותו והחליפו סיסמאות ממכשיר אחר. אם ההודעה שלכם הוסתרה בטעות, היא תוחזר אחרי בדיקה.

</div>
"""
HELD_BACK = "_This text was held back automatically: it asks to run a command. The maintainer will look at it._"

# Matched on the text of normalize().
COMMANDS = [
    # PowerShell that runs what it downloads, or hides what it runs.
    r"\b(iex|invoke-expression)\b\s*([$&\"']|\(\s*([$&\"'(\[]|irm\b|iwr\b|curl\b|wget\b|invoke-|new-object\b))",
    r"\|\s*(iex|invoke-expression)\b",
    r"\b(irm|iwr|invoke-restmethod|invoke-webrequest)\s+(-\w+\s+)*[\"'(]*(\$|https?:|[\w-]+\.[\w-]+)",
    r"\bdownload(string|file|data)\s*\(\s*[\"'$(]",
    r"\bstart-bitstransfer\b|\bbitsadmin\b.{0,80}/transfer",
    r"::\s*frombase64string\b",
    r"\b(powershell|pwsh)(\.exe)?\b[^\n]{0,120}\s-((e|ec|en|enc|encodedcommand)\s|(w|windowstyle)\s+(h|hidden|1)\b)",
    # Windows programs that run remote code.
    r"\bmshta(\.exe)?\s+[\"']?(https?:|javascript:|vbscript:|\\\\|[\w-]+(\.[\w-]+)+/)|\bcertutil\b[^\n]{0,80}-(urlcache|decode)",
    r"\b(regsvr32|rundll32|msiexec|wscript|cscript)(\.exe)?\b[^\n]{0,80}https?:",
    # A download given to a shell or an interpreter.
    r"\b(curl|wget)\b[^\n|]{0,300}\|\s*(sudo\s+)?(ba|z|da)?sh\b",
    r"\b(curl|wget)\b[^\n|]{0,300}\|\s*(sudo\s+)?(python3?|perl|node|cmd|powershell)\b",
    r"\b(ba|z)?sh\s+(-c\s+)?[$<]\(\s*(curl|wget)\b",
    r"\b(curl|bitsadmin)(\.exe)?\b[^\n]{0,200}(&&?|;)\s*(start|call|cmd|\.\\|%)",
]
# "Open PowerShell and paste this", in the languages of the reports.
SHELL = r"(powershell|pwsh|command prompt|terminal|cmd|win\s*\+\s*[rx]|run dialog|שורת הפקודה|מסוף|טרמינל)"
PASTE = r"(paste|(execute|run|type|enter) (this|the following)|הדביקו|תדביקו?|הריצו|תריצו?|העתיקו)"
FENCE = re.compile(r"(?:```|~~~)[ \t]*([\w+-]*)(?![\w+-])[^\n]*\n(.*?)(?:```|~~~|\Z)", re.S)
INLINE = re.compile(r"`[^`\n]{4,}`")
SHELL_FENCES = {"powershell", "ps1", "ps", "pwsh", "cmd", "bat", "batch", "shell", "sh", "bash", "console"}

URL = re.compile(r"https?://([^\s/<>()\[\]\"']+)([^\s<>()\[\]\"']*)", re.I)
SHORTENERS = {
    "bit.ly", "tinyurl.com", "t.co", "goo.gl", "is.gd", "v.gd", "cutt.ly", "rb.gy", "shorturl.at",
    "rebrand.ly", "ow.ly", "t.ly", "tiny.cc", "s.id", "did.li",
}
FILE_HOSTS = {"mediafire.com", "mega.nz", "gofile.io", "anonfiles.com", "workupload.com", "pixeldrain.com", "files.fm"}
PROGRAMS = re.compile(r"\.(exe|msi|msix|bat|cmd|ps1|vbs|vbe|jse|wsf|hta|scr|lnk|iso|img|reg|jar)$")
ARCHIVES = re.compile(r"\.(zip|rar|7z|tar|gz|tgz|xz|cab|apk|apks|xapk|apkm)$")
# The names Andruna gives the problem reports it saves, in both languages.
OWN_REPORT = re.compile(r"andruna[^/]*?\d{4}-\d{2}-\d{2}[^/]*\.zip$")
MAX_NAME = 150
# Pages of this repository, and what only its maintainers publish; not its
# "raw" files, which can be those of anybody's pull request.
PROJECT = re.compile(r"/abaye123/andruna(/(issues|pull|releases|blob|tree|wiki|commit|actions)\b|/?$)")
# Cyrillic letters that look like Latin ones.
LOOKALIKES = str.maketrans("аеорсухіјѕԁһ", "aeopcyxijsdh")


def normalize(text):
    """Undoes what hides a command from a pattern: look-alike characters,
    invisible ones, PowerShell's and cmd's escapes, and split strings."""
    text = unicodedata.normalize("NFKC", html.unescape(text))
    text = "".join(c for c in text if unicodedata.category(c) != "Cf")
    text = re.sub(r"['\"]\s*\+\s*['\"]", "", text)
    text = re.sub(r"(?<=\w)[`^](?=\w)", "", text)
    return text.lower().translate(LOOKALIKES)


def is_host(host, names):
    return any(host == n or host.endswith("." + n) for n in names)


def why_hidden(text, own_issue):
    """Why this text of a stranger is hidden, or None. `own_issue`: written by
    the one who opened the issue, who may attach files of any name."""
    plain = normalize(text or "")
    for p in COMMANDS:
        if re.search(p, plain, re.ASCII):
            return "command"
    fences = [(lang, code.strip()) for lang, code in FENCE.findall(plain)]
    asks = re.search(SHELL, plain) and re.search(PASTE, plain)
    if asks and (INLINE.search(plain) or any(code for lang, code in fences if lang in SHELL_FENCES or len(code.splitlines()) <= 3)):
        return "command"
    for host, path in URL.findall(plain):
        host = host.split("@")[-1].split(":")[0].removeprefix("www.")
        path = unquote(path.split("?")[0].split("#")[0]).rstrip(".,;:!*_`")
        if is_host(host, SHORTENERS):
            return "link"
        if host == "github.com" and ".." not in path and PROJECT.match(path):
            continue
        if host == "f-droid.org":
            continue
        if is_host(host, FILE_HOSTS) or PROGRAMS.search(path):
            return "download"
        if ARCHIVES.search(path) and not own_issue:
            attached = host == "github.com" and path.startswith("/user-attachments/files/")
            name = path.rsplit("/", 1)[-1]
            if not (attached and len(name) <= MAX_NAME and OWN_REPORT.search(name)):
                return "download"
    return None


def decide(event):
    """(what to hide: "comment", "issue" or None; why)."""
    issue = event.get("issue") or {}
    comment = event.get("comment")
    item = comment or issue
    if event.get("action") not in ("opened", "created", "edited") or item.get("author_association") in TRUSTED:
        return None, None
    writer = item.get("user") or {}
    owner = ((event.get("repository") or {}).get("owner") or {}).get("id")
    if writer.get("type") == "Bot" or (owner is not None and writer.get("id") == owner):
        return None, None
    # Only the maintainers can edit what somebody else wrote: for example to
    # put back what was held back by mistake.
    if event["action"] == "edited" and (event.get("sender") or {}).get("id") != writer.get("id"):
        return None, None
    own = comment is None or writer.get("id") == (issue.get("user") or {}).get("id")
    why = why_hidden(item.get("body"), own)
    if why is None:
        return None, None
    if comment is not None:
        return "comment", why
    # A real report is not replaced for a link in it.
    return ("issue", why) if why == "command" else (None, None)


def gh(*args, data=None):
    r = subprocess.run(
        ["gh", "api", *args] + (["--input", "-"] if data is not None else []),
        input=None if data is None else json.dumps(data), text=True, encoding="utf-8",
        capture_output=True, timeout=60, check=False,
    )
    if r.returncode != 0:
        raise RuntimeError(f"gh api {args[0]}: {r.stderr.strip()[:300]}")
    return json.loads(r.stdout) if r.stdout.strip() else None


def hide_comment(node_id):
    query = "mutation($id: ID!) { minimizeComment(input: {subjectId: $id, classifier: SPAM}) { minimizedComment { isMinimized } } }"
    r = gh("graphql", data={"query": query, "variables": {"id": node_id}})
    if r.get("errors") or not r["data"]["minimizeComment"]["minimizedComment"]["isMinimized"]:
        raise RuntimeError(f"not hidden: {r.get('errors')}")


def warn_once(repo, number):
    page = 1
    while True:
        comments = gh(f"repos/{repo}/issues/{number}/comments?per_page=100&page={page}")
        if any(c["user"]["login"] == "github-actions[bot]" and MARK in (c["body"] or "") for c in comments):
            return
        if len(comments) < 100:
            break
        page += 1
    gh(f"repos/{repo}/issues/{number}/comments", data={"body": WARNING})


def main():
    with open(os.environ["GITHUB_EVENT_PATH"], encoding="utf-8") as f:
        event = json.load(f)
    repo = os.environ["GITHUB_REPOSITORY"]
    what, why = decide(event)
    if what is None:
        print("nothing to hide")
        return 0
    number = int(event["issue"]["number"])
    if what == "comment":
        hide_comment(event["comment"]["node_id"])
    else:
        gh("-X", "PATCH", f"repos/{repo}/issues/{number}", data={"body": HELD_BACK})
    print(f"hid the {what} of issue {number}: {why}")
    warn_once(repo, number)
    return 0


if __name__ == "__main__":
    sys.exit(main())
