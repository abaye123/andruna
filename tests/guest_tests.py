"""Runs the tests of andruna-sysd that need the guest, and checks that none
of them is forgotten.

ci.yml runs every test of the crate without a guest. One that needs it then
says "skipped" and passes, so it tests something only where framework.yml
(or gles.yml) runs it with ANDRUNA_REQUIRE_GUEST=1 and
ANDRUNA_REQUIRE_FRAMEWORK=1. crates/andruna-sysd/tests/guest-tests.toml says
in which shard of framework.yml that is, or why it is nowhere.

usage: python tests/guest_tests.py check
           exits 1 when a test that needs the guest is in no list, or when
           the list and the workflows disagree
       python tests/guest_tests.py run <shard> [cargo options]
       python tests/guest_tests.py run <test>,<test> [cargo options]
           builds the tests and runs them one after another, all of them
           also when one fails; the output of each goes to
           out/guest-tests/<test>.txt, the logs and pictures of a failed one
           to out/guest-tests/<test>/; exits 1 when one failed

A test that skips something itself ("skipped: ...") has failed here: both
variables are set, so it would otherwise pass without having tested anything.
`may_skip` in the list names the exceptions, each for one such line.
"""

import json
import os
import re
import shutil
import subprocess
import sys
import time
import tomllib

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CRATE = os.path.join(REPO, "crates", "andruna-sysd")
LIST = os.path.join(CRATE, "tests", "guest-tests.toml")
OUT = os.path.join(REPO, "out", "guest-tests")
WORKFLOWS = os.path.join(REPO, ".github", "workflows")
# The workflows that bring a guest; `--test <name>` there is a step of its own.
GUEST_WORKFLOWS = ["framework.yml", "gles.yml"]
# A test of the crate that needs the guest has one of these: the helpers that
# find it are in tests/common, and the variables make a missing one a failure.
NEEDS = re.compile(
    r"^\s*(pub )?mod common;|ANDRUNA_REQUIRE_(GUEST|FRAMEWORK|GLES|MICROG)\b", re.M)
TIMEOUT_S = 900
TAIL_LINES = 60


def read(path):
    with open(path, encoding="utf-8") as f:
        return f.read()


def code_lines(text):
    """The lines of a workflow that are not comments."""
    return [l for l in text.splitlines() if not l.lstrip().startswith("#")]


def problems(sources, lists, workflows):
    """What is wrong, as sentences. `sources`: the text of each test file by
    its name; `lists`: guest-tests.toml; `workflows`: their texts by name."""
    out = []
    shards = lists.get("shards", {})
    reasons = {k: lists.get(k, {}) for k in ("excluded", "no_guest")}
    own, used = set(), set()
    for name in GUEST_WORKFLOWS:
        for line in code_lines(workflows.get(name, "")):
            if re.search(r"-p andruna-sysd\b", line):
                own.update(re.findall(r"--test ([a-z0-9_]+)", line))
    framework = "\n".join(code_lines(workflows.get("framework.yml", "")))
    for shard in shards:
        if re.search(rf"^\s*-?\s*shard: .*\b{re.escape(shard)}\b", framework, re.M):
            used.add(shard)
    places = {}
    for shard, names in shards.items():
        if shard not in used:
            out.append(f"shard `{shard}` is not run by framework.yml")
        for n in names:
            places.setdefault(n, []).append(f"shard `{shard}`")
    for k in ("excluded", "no_guest"):
        for n in reasons[k]:
            places.setdefault(n, []).append(f"`{k}`")
    for n in own:
        places.setdefault(n, []).append("a step of its own")
    for n, where in sorted(places.items()):
        if len(where) > 1:
            out.append(f"{n} is in more than one place: {', '.join(where)}")
        if n not in sources:
            out.append(f"{n} is in {where[0]}, but there is no tests/{n}.rs")
    for k, names in reasons.items():
        for n, why in names.items():
            if not isinstance(why, str) or not why.strip():
                out.append(f"{n} is in `{k}` without a reason")
    for n, skip in lists.get("may_skip", {}).items():
        if not any(n in names for names in shards.values()):
            out.append(f"{n} is in `may_skip`, but in no shard")
        if not skip.get("line", "").strip() or not skip.get("why", "").strip():
            out.append(f"{n} is in `may_skip` without the line or without a reason")
    for n, text in sorted(sources.items()):
        if n not in places and NEEDS.search(text):
            out.append(f"tests/{n}.rs uses the guest, but guest-tests.toml does not name it")
    return out


def check():
    tests = os.path.join(CRATE, "tests")
    sources = {f[:-3]: read(os.path.join(tests, f))
               for f in os.listdir(tests) if f.endswith(".rs")}
    workflows = {f: read(os.path.join(WORKFLOWS, f)) for f in GUEST_WORKFLOWS}
    lists = tomllib.loads(read(LIST))
    found = problems(sources, lists, workflows)
    for p in found:
        print(f"guest tests: {p}")
    if found:
        print("Add a test to a shard of crates/andruna-sysd/tests/guest-tests.toml, or say there"
              " why it is in none.")
        return 1
    n = sum(len(v) for v in lists["shards"].values())
    print(f"guest tests: {n} in {len(lists['shards'])} shards, {len(lists['excluded'])} excluded")
    return 0


def build(names, options):
    """Builds the tests in one go; the path of each executable."""
    cmd = ["cargo", "test", "-p", "andruna-sysd", "--no-run",
           "--message-format=json-render-diagnostics", *options]
    for n in names:
        cmd += ["--test", n]
    r = subprocess.run(cmd, cwd=REPO, stdout=subprocess.PIPE, encoding="utf-8")
    if r.returncode:
        sys.exit("guest tests: the build failed")
    exes = {}
    for line in r.stdout.splitlines():
        if not line.startswith("{"):
            continue
        m = json.loads(line)
        if m.get("reason") == "compiler-artifact" and m.get("executable") \
                and m["target"]["kind"] == ["test"]:
            exes[m["target"]["name"]] = m["executable"]
    missing = [n for n in names if n not in exes]
    if missing:
        sys.exit(f"guest tests: not built: {', '.join(missing)}")
    return exes


def keep_files(exe, since, to):
    """Copies the logs and pictures a test wrote below cargo's directory for
    them (target/[<triple>/]tmp)."""
    tmp = os.path.normpath(os.path.join(os.path.dirname(exe), "..", "..", "tmp"))
    for d, _, files in os.walk(tmp):
        for f in files:
            if f != "sysd.log" and not f.endswith(".png"):
                continue
            src = os.path.join(d, f)
            try:
                if os.path.getmtime(src) < since:
                    continue
                os.makedirs(to, exist_ok=True)
                shutil.copy(src, os.path.join(
                    to, os.path.relpath(src, tmp).replace(os.sep, "-").replace(" ", "_")))
            except OSError as e:
                print(f"  not kept: {src}: {e}")


def verdict(code, output, may_skip):
    """(result, what to say about it) of one test program; `may_skip` is the
    text of the line it may skip with, or None."""
    lines = [l for l in output.splitlines() if not l.startswith("ts=")]
    skips = [l.strip() for l in lines if l.startswith("skipped: ")]
    if code is None:
        return "timeout", f"no end after {TIMEOUT_S} s"
    if code:
        bad = re.findall(r"^test (\S+) \.\.\. FAILED", output, re.M)
        return "FAILED", ", ".join(bad) or f"exit code {code}"
    wrong = [s for s in skips if may_skip is None or may_skip not in s]
    if wrong:
        return "SKIPPED", wrong[0]
    passed = sum(int(n) for n in re.findall(r"^test result: ok\. (\d+) passed", output, re.M))
    if not passed:
        return "SKIPPED", "no test ran"
    return "ok", "; ".join([f"{passed} passed"] + skips)


def run(which, options):
    lists = tomllib.loads(read(LIST))
    names = lists["shards"].get(which) or which.split(",")
    shutil.rmtree(OUT, ignore_errors=True)
    os.makedirs(OUT)
    t = time.time()
    exes = build(names, options)
    built = time.time() - t
    print(f"built {len(names)} tests in {built:.0f} s", flush=True)
    env = dict(os.environ, ANDRUNA_REQUIRE_GUEST="1", ANDRUNA_REQUIRE_FRAMEWORK="1")
    rows = []
    for n in names:
        path = os.path.join(OUT, f"{n}.txt")
        start = time.time()
        with open(path, "wb") as f:
            p = subprocess.Popen([exes[n], "--nocapture"], cwd=CRATE, env=env,
                                 stdin=subprocess.DEVNULL, stdout=f, stderr=subprocess.STDOUT)
            try:
                code = p.wait(TIMEOUT_S)
            except subprocess.TimeoutExpired:
                code = None
                subprocess.run(["taskkill", "/T", "/F", "/PID", str(p.pid)], capture_output=True)
                p.wait()
        seconds = time.time() - start
        with open(path, encoding="utf-8", errors="replace") as f:
            output = f.read()
        result, note = verdict(code, output, lists.get("may_skip", {}).get(n, {}).get("line"))
        rows.append((n, result, seconds, note))
        print(f"{n}: {result}, {seconds:.0f} s, {note}", flush=True)
        if result != "ok":
            keep_files(exes[n], start, os.path.join(OUT, n))
            print(f"::group::{n}: the end of its output")
            print("\n".join(output.splitlines()[-TAIL_LINES:]))
            print("::endgroup::", flush=True)
    failed = [r for r in rows if r[1] != "ok"]
    table = [f"### Guest tests: {which if which in lists['shards'] else 'chosen'}", "",
             f"{len(rows) - len(failed)} of {len(rows)} passed, build {built:.0f} s,"
             f" run {sum(r[2] for r in rows):.0f} s", "",
             "| Test | Result | Seconds | |", "| --- | --- | ---: | --- |"]
    table += [f"| {n} | {r} | {s:.0f} | {note.replace('|', '/')} |" for n, r, s, note in rows]
    text = "\n".join(table) + "\n"
    print("\n" + text)
    with open(os.path.join(OUT, "results.md"), "w", encoding="utf-8") as f:
        f.write(text)
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        with open(summary, "a", encoding="utf-8") as f:
            f.write(text)
    if failed:
        print(f"guest tests: failed: {', '.join(r[0] for r in failed)}")
        return 1
    return 0


def main(args):
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    if args == ["check"]:
        return check()
    if len(args) >= 2 and args[0] == "run":
        return run(args[1], args[2:])
    sys.exit(__doc__)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
