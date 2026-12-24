#!/usr/bin/env python3
"""Finds one-way AIDL methods whose implementation asks for the calling
process: Binder.getCallingPid() is 0 in a one-way call, so a process looked
up by it is never found (the calling uid is known).

Reads the compiled classes with javap: which methods of each implemented
interface are one-way from the flags its Proxy sends them with, and what
their implementations call, through the services' own methods and lambdas. A
call through an interface or to an overriding method is not followed.

A method for which 0 is an answer is in ALLOWED, with the reason.

Usage: check_oneway.py <classes dir> <class path>...
"""

import os
import re
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

PID = "android/os/Binder.getCallingPid:()I"

# "<interface>.<method>": why it works without the process.
ALLOWED = {
    "IActivityManager.getMimeTypeFilterAsync":
        "the server itself asks the provider, on a thread of its own",
    "IAutoFillManager.addClient": "asks only for the package's state",
}

CLASS = re.compile(r"^(?:[\w ]+ )?(?:class|interface|enum) ([\w.$]+)(?:<.*?>)?.*\{$")
CALL = re.compile(r"\binvoke\w+ +#\d+(?:, +\d+)? +// (?:Interface)?Method (\S+)$")


def javap(args, classpath):
    def run(names):
        r = subprocess.run(["javap", "-p", "-c", "-s", "-cp", classpath, *names],
                           # String constants come in the console's encoding.
                           capture_output=True, text=True, encoding="utf-8", errors="replace")
        if r.returncode != 0:
            raise SystemExit(f"javap: {r.stderr.strip() or r.stdout.strip()}")
        return r.stdout

    # Windows takes a command line of 32767 characters.
    with ThreadPoolExecutor(4) as pool:
        return "\n".join(pool.map(run, [args[i:i + 200] for i in range(0, len(args), 200)]))


def parse(text):
    """{class: (super, {name:descriptor: [code line]})}, names with slashes."""
    classes, cls, name, code = {}, None, None, None
    for line in text.splitlines():
        if line.endswith("{") and not line.startswith(" "):
            m = CLASS.match(line)
            if not m:
                raise SystemExit(f"javap: not a class: {line}")
            cls = m.group(1).replace(".", "/")
            sup = re.search(r"\bextends ([\w.$]+)", re.sub(r"<[^{]*>", "", line))
            sup = sup.group(1).replace(".", "/") if sup and " interface " not in f" {line}" else None
            classes[cls] = (sup, {})
            name = code = None
        elif cls and line.startswith("  ") and line[2:3] not in ("", " ") and line.endswith(";"):
            head = line.strip()
            name = None
            if "(" in head:
                name = head[:head.index("(")].split()[-1]
                if name.replace(".", "/") == cls:
                    name = '"<init>"'
            code = None
        elif cls and name and line.startswith("    descriptor: "):
            code = classes[cls][1].setdefault(f"{name}:{line.split(': ', 1)[1]}", [])
        elif code is not None:
            code.append(line)
    return classes


def oneway(stubs, classpath):
    """The one-way methods (name:descriptor) of the interface of each stub."""
    found = {s: set() for s in stubs}
    proxies = parse(javap([f"{s}$Proxy".replace("/", ".") for s in stubs], classpath))
    for proxy, (_, methods) in proxies.items():
        for m, code in methods.items():
            for i, line in enumerate(code):
                if "android/os/IBinder.transact:" in line and "iconst_1" in code[i - 1]:
                    found[proxy.removesuffix("$Proxy")].add(m)
    return found


class Program:
    def __init__(self, classes):
        self.classes = classes

    def stub_of(self, cls):
        while cls in self.classes:
            cls = self.classes[cls][0]
        return cls if cls and cls.endswith("$Stub") else None

    def resolve(self, cls, method):
        while cls in self.classes:
            sup, methods = self.classes[cls]
            if method in methods:
                return cls, method
            cls = sup
        return None

    def calls(self, cls, method):
        methods = self.classes[cls][1]
        for line in methods[method]:
            m = CALL.search(line)
            if m:
                target = m.group(1)
                owner, _, name = target.split(":", 1)[0].rpartition(".")
                yield (owner.strip('"') or cls), f"{name}:{target.split(':', 1)[1]}"
        name = method.split(":", 1)[0]
        for other in methods:
            if other.startswith(f"lambda${name}$"):
                yield cls, other

    def path_to_pid(self, cls, method):
        """How `method` comes to ask for the pid, or None."""
        todo, seen = [((cls, method), None)], {}
        while todo:
            at, by = todo.pop(0)
            if at in seen:
                continue
            seen[at] = by
            for owner, m in self.calls(*at):
                if f"{owner}.{m}" == PID:
                    path = []
                    while at:
                        path.append(f"{at[0].rsplit('/', 1)[1]}.{at[1].split(':', 1)[0]}")
                        at = seen[at]
                    return path[::-1]
                target = self.resolve(owner, m)
                if target and target not in seen:
                    todo.append((target, at))
        return None


def check(classes_dir, classpath):
    """The one-way methods that ask for the pid, as lines to print."""
    names = sorted(f.relative_to(classes_dir).with_suffix("").as_posix().replace("/", ".")
                   for f in Path(classes_dir).rglob("*.class"))
    program = Program(parse(javap(names, str(classes_dir))))
    found = {cls: program.stub_of(cls) for cls in program.classes if "/gen/" not in cls}
    found = {cls: stub for cls, stub in found.items() if stub}
    stubs = oneway(sorted(set(found.values())), os.pathsep.join(str(c) for c in classpath))
    bad, used, count = [], set(), 0
    for cls, stub in sorted(found.items()):
        for m in sorted(stubs[stub]):
            at = program.resolve(cls, m)
            if at is None or at[0] != cls:
                continue
            count += 1
            path = program.path_to_pid(*at)
            if path is None:
                continue
            key = f"{stub.rsplit('/', 1)[1].removesuffix('$Stub')}.{m.split(':', 1)[0]}"
            if key in ALLOWED:
                used.add(key)
            else:
                bad.append(f"{key} is one-way, and asks for the calling pid: {' > '.join(path)}")
    if count == 0:
        bad.append("no one-way method found: the check does not work")
    bad += [f"{key} is in ALLOWED without a need" for key in sorted(set(ALLOWED) - used)]
    print(f"one-way methods: {count} in {len(stubs)} interfaces, {len(used)} allowed")
    return bad


if __name__ == "__main__":
    problems = check(sys.argv[1], sys.argv[2:])
    print("\n".join(problems))
    sys.exit(1 if problems else 0)
