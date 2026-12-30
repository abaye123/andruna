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
           (`quick` among the names: the list of quick.yml)
           builds the tests and runs them one after another, all of them
           also when one fails; the output of each goes to
           out/guest-tests/<test>.txt, the logs and pictures of a failed one
           to out/guest-tests/<test>/; exits 1 when one failed
       python tests/guest_tests.py build [--only <tests>] [cargo options]
           builds every test that framework.yml runs, or the named ones, for
           the next two
       python tests/guest_tests.py run <shard or tests> --built
           runs those instead of building
       python tests/guest_tests.py one --test <test> [arguments of the test]
           runs a single one of them, its output and exit code as they are

A test that skips something itself ("skipped: ...") has failed here: both
variables are set, so it would otherwise pass without having tested anything.
`may_skip` in the list names the exceptions, each for one such line. Other
lines that say "skipped" (a step left out) are shown in the table.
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
# What is known of the built tests (`build`): a job of framework.yml builds
# them once for all the jobs that run them.
INDEX = os.path.join(REPO, "out", "guest-tests-built.json")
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


def steps(line):
    """The tests of the crate that a line of a workflow runs by name."""
    if not re.search(r"-p andruna-sysd\b|guest_tests\.py one\b", line):
        return []
    return re.findall(r"--test ([a-z0-9_]+)", line)


def problems(sources, lists, workflows):
    """What is wrong, as sentences. `sources`: the text of each test file by
    its name; `lists`: guest-tests.toml; `workflows`: their texts by name."""
    out = []
    shards = lists.get("shards", {})
    reasons = {k: lists.get(k, {}) for k in ("excluded", "no_guest")}
    own, used = set(), set()
    for name in GUEST_WORKFLOWS:
        for line in code_lines(workflows.get(name, "")):
            own.update(steps(line))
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
        if not any(n in names for names in shards.values()) \
                and n not in lists.get("quick", {}).get("tests", []):
            out.append(f"{n} is in `may_skip`, but in no shard")
        if not skip.get("line", "").strip() or not skip.get("why", "").strip():
            out.append(f"{n} is in `may_skip` without the line or without a reason")
    for n in lists.get("quick", {}).get("tests", []):
        if n not in own and not any(n in names for names in shards.values()):
            out.append(f"{n} is in `quick`, but framework.yml does not run it")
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


def cargo(names, options, *more):
    """The command that builds and runs the tests, as by hand."""
    chosen = [a for n in names for a in ("--test", n)]
    return ["cargo", "test", "-p", "andruna-sysd", *options, *chosen, *more]


def executables(messages):
    """The test programs in the messages of `cargo test --no-run
    --message-format=json`, by the name of the test."""
    out = {}
    for line in messages.splitlines():
        if not line.startswith("{"):
            continue
        m = json.loads(line)
        if m.get("reason") == "compiler-artifact" and m.get("executable") \
                and "test" in m["target"]["kind"]:
            out[m["target"]["name"]] = m["executable"]
    return out


def build(options):
    lists = tomllib.loads(read(LIST))
    names = {n for shard in lists["shards"].values() for n in shard}
    for line in code_lines(read(os.path.join(WORKFLOWS, "framework.yml"))):
        names.update(steps(line))
    if options[:1] == ["--only"]:
        names, options = chosen(lists, options[1]), options[2:]
    names = sorted(names)
    p = subprocess.run(cargo(names, options, "--no-run", "--message-format=json-render-diagnostics"),
                       cwd=REPO, stdout=subprocess.PIPE, encoding="utf-8")
    if p.returncode:
        sys.exit("guest tests: the build failed")
    built = executables(p.stdout)
    missing = [n for n in names if n not in built]
    if missing:
        sys.exit(f"guest tests: not built: {', '.join(missing)}")
    # Beside cargo's `deps`, as some tests look for programs from their own place.
    to = os.path.join(os.path.dirname(os.path.dirname(built[names[0]])), "guest-tests")
    shutil.rmtree(to, ignore_errors=True)
    os.makedirs(to)
    for n in names:
        shutil.copy(built[n], os.path.join(to, f"{n}.exe"))
    os.makedirs(os.path.dirname(INDEX), exist_ok=True)
    with open(INDEX, "w", encoding="utf-8") as f:
        json.dump({"options": options, "tests": names, "dir": os.path.relpath(to, REPO)}, f)
    print(f"guest tests: {len(names)} built")
    return 0


def built_index():
    """What `build` wrote, for running its tests as cargo would."""
    try:
        index = json.loads(read(INDEX))
    except OSError:
        sys.exit("guest tests: nothing was built (python tests/guest_tests.py build)")
    os.makedirs(tmp_dir(index["options"]), exist_ok=True)
    return index


def built_command(index, name, *more):
    if name not in index["tests"]:
        sys.exit(f"guest tests: {name} was not built")
    return [os.path.join(REPO, index["dir"], f"{name}.exe"), *more]


def one(args):
    if len(args) < 2 or args[0] != "--test":
        sys.exit(__doc__)
    more = [a for a in args[2:] if a != "--"]
    return subprocess.run(built_command(built_index(), args[1], *more), cwd=CRATE).returncode


def tmp_dir(options):
    """Cargo's directory for the files of tests: target/[<triple>/]tmp."""
    target = os.environ.get("CARGO_TARGET_DIR") or os.path.join(REPO, "target")
    triple = options[options.index("--target") + 1] if "--target" in options else ""
    return os.path.join(target, triple, "tmp")


def keep_files(options, since, to):
    """Copies the logs and pictures a test wrote below cargo's directory for
    them (target/[<triple>/]tmp)."""
    tmp = tmp_dir(options)
    for d, _, files in os.walk(tmp):
        for f in files:
            # With what was rotated out of the log: sysd.<n>.log.
            if not re.fullmatch(r"sysd(\.\d+)?\.log|.*\.png", f):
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
    steps = [l.strip() for l in lines if "skipped" in l and l.strip() not in skips]
    return "ok", "; ".join([f"{passed} passed", *skips, *steps])


def chosen(lists, which):
    """The tests of a shard, or those named; `quick` is that list, and may
    stand among the names."""
    if which in lists["shards"]:
        return lists["shards"][which]
    names = []
    for w in which.split(","):
        names += lists["quick"]["tests"] if w == "quick" else [w.strip()] if w.strip() else []
    return list(dict.fromkeys(names))


def run(which, options):
    lists = tomllib.loads(read(LIST))
    names = chosen(lists, which)
    shutil.rmtree(OUT, ignore_errors=True)
    os.makedirs(OUT)
    t = time.time()
    if options == ["--built"]:
        index = built_index()
        options = index["options"]
        commands = {n: built_command(index, n, "--nocapture") for n in names}
        cwd = CRATE
    else:
        if subprocess.run(cargo(names, options, "--no-run"), cwd=REPO).returncode:
            sys.exit("guest tests: the build failed")
        commands = {n: cargo([n], options, "--", "--nocapture") for n in names}
        cwd = REPO
    built = time.time() - t
    print(f"built {len(names)} tests in {built:.0f} s", flush=True)
    env = dict(os.environ, ANDRUNA_REQUIRE_GUEST="1", ANDRUNA_REQUIRE_FRAMEWORK="1")
    rows = []
    for n in names:
        path = os.path.join(OUT, f"{n}.txt")
        start = time.time()
        with open(path, "wb") as f:
            p = subprocess.Popen(commands[n], cwd=cwd, env=env,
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
            keep_files(options, start, os.path.join(OUT, n))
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
    if args and args[0] == "build":
        return build(args[1:])
    if args and args[0] == "one":
        return one(args[1:])
    if len(args) >= 2 and args[0] == "run":
        return run(args[1], args[2:])
    sys.exit(__doc__)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
