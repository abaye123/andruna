#!/usr/bin/env python3
"""Checks that the members of the public SDK API work in the framework's jars
as they are built: the repair step of build.py (repair.py) replaces a method
that does not compile by `throw new UnsupportedOperationException("Andruna:
not built: ...")`, removes a member whose signature does not compile and the
initializer of a constant it cannot evaluate. An app that calls such a method
ends with an exception Android never throws there.

The public API is read from the API signature files api_check.py uses. For
every class of it that the jars have, each public member must be:

  stubbed    not a method whose body the repair step replaced
  missing    there, in the class or what it inherits
  constant   for a field with a value in the signature file, a compile-time
             constant of that value

A member that is deliberately left so is listed in api-stubbed.txt with the
reason; any other one fails the check, and so does an entry that no longer
matches anything. All stubbed methods, public or not, go to the report.

Usage:
  api_members.py [--jar J]... [--report out.json] [--list]
    --jar      a class jar of the boot class path (default:
               out/framework/*-classes.jar and the core libraries' classes)
    --list     print every stubbed method, public or not
Exit status: 0 when every finding is listed, 1 otherwise.
"""

import argparse
import json
import re
import struct
import sys
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.dont_write_bytecode = True
import api_check  # noqa: E402

ROOT = HERE.parents[1]
OUT = ROOT / "out" / "framework"
ALLOWED = HERE / "api-stubbed.txt"
STUB = b"Andruna: not built"

PRIMITIVES = {"B": "byte", "C": "char", "D": "double", "F": "float", "I": "int",
              "J": "long", "S": "short", "Z": "boolean", "V": "void"}


# --- class files ----------------------------------------------------------------


class ClassFile:
    """The members of a class file: name, superclass, interfaces, methods
    [(name, descriptor, access, stub reason or None)] and fields
    {name: (access, constant or None)}."""

    def __init__(self, data):
        self.data = data
        n, off = struct.unpack_from(">H", data, 8)[0], 10
        pool = [None] * n
        i = 1
        while i < n:
            tag = data[off]
            if tag == 1:
                (ln,) = struct.unpack_from(">H", data, off + 1)
                pool[i] = (1, data[off + 3:off + 3 + ln])
                off += 3 + ln
            elif tag in (3, 4):
                pool[i] = (tag, struct.unpack_from(">i" if tag == 3 else ">f", data, off + 1)[0])
                off += 5
            elif tag in (5, 6):
                pool[i] = (tag, struct.unpack_from(">q" if tag == 5 else ">d", data, off + 1)[0])
                off += 9
                i += 1
            elif tag in (7, 8, 16, 19, 20):
                pool[i] = (tag, struct.unpack_from(">H", data, off + 1)[0])
                off += 3
            elif tag in (9, 10, 11, 12, 17, 18):
                pool[i] = (tag, struct.unpack_from(">HH", data, off + 1))
                off += 5
            elif tag == 15:
                pool[i] = (tag, None)
                off += 4
            else:
                raise ValueError(f"constant pool tag {tag}")
            i += 1
        self.pool = pool
        self.access, this, sup, n_if = struct.unpack_from(">HHHH", data, off)
        off += 8
        self.name = self.utf8(pool[this][1])
        self.super = self.utf8(pool[sup][1]) if sup else None
        self.interfaces = [self.utf8(pool[x][1])
                           for x in struct.unpack_from(f">{n_if}H", data, off)]
        off += 2 * n_if
        reasons = {}
        if STUB in data:
            for i, c in enumerate(pool):
                if c and c[0] == 8 and pool[c[1]][1].startswith(STUB):
                    reasons[i] = self.utf8(c[1])
        self.fields, self.methods = {}, []
        (count,) = struct.unpack_from(">H", data, off)
        off += 2
        for _ in range(count):
            acc, name, _desc, attrs, off = self.member(off)
            value = None
            for a, s, _e in attrs:
                if a == "ConstantValue":
                    tag, v = pool[struct.unpack_from(">H", data, s)[0]]
                    value = self.utf8(v) if tag == 8 else v
            self.fields[name] = (acc, value)
        (count,) = struct.unpack_from(">H", data, off)
        off += 2
        for _ in range(count):
            acc, name, desc, attrs, off = self.member(off)
            reason = None
            for a, s, e in attrs:
                if a == "Code" and reasons:
                    reason = self.stub_reason(data[s + 8:e], reasons)
            self.methods.append((name, desc, acc, reason))

    def utf8(self, i):
        return self.pool[i][1].decode("utf-8", errors="replace")

    def member(self, off):
        acc, name, desc, n = struct.unpack_from(">HHHH", self.data, off)
        off += 8
        attrs = []
        for _ in range(n):
            a, ln = struct.unpack_from(">HI", self.data, off)
            attrs.append((self.utf8(a), off + 6, off + 6 + ln))
            off += 6 + ln
        return acc, self.utf8(name), self.utf8(desc), attrs, off

    @staticmethod
    def stub_reason(code, reasons):
        """The reason of a body that makes an exception with a "not built"
        message: new, dup, then ldc or ldc_w of it."""
        for i, reason in reasons.items():
            pats = [b"\x59\x13" + struct.pack(">H", i)]
            if i < 256:
                pats.append(b"\x59\x12" + bytes([i]))
            for p in pats:
                at = code.find(p)
                while at >= 0:
                    if at >= 3 and code[at - 3] == 0xBB:
                        return reason
                    at = code.find(p, at + 1)
        return None


def descriptor_params(desc):
    """The simple names of a method descriptor's parameter types."""
    out, i = [], 1
    while desc[i] != ")":
        dims = 0
        while desc[i] == "[":
            dims += 1
            i += 1
        if desc[i] == "L":
            j = desc.index(";", i)
            t = re.split(r"[/$]", desc[i + 1:j])[-1]
            i = j + 1
        else:
            t = PRIMITIVES[desc[i]]
            i += 1
        out.append(t + "[]" * dims)
    return out


class Jars:
    def __init__(self, paths):
        self.where, self.cache = {}, {}
        self.zips = [zipfile.ZipFile(p) for p in paths]
        for z in self.zips:
            for n in z.namelist():
                if n.endswith(".class") and not n.endswith("-info.class"):
                    self.where.setdefault(n[:-len(".class")], z)

    def get(self, name):
        if name not in self.cache:
            z = self.where.get(name)
            self.cache[name] = ClassFile(z.read(name + ".class")) if z else None
        return self.cache[name]

    def lineage(self, name):
        """The class, its superclasses and all their interfaces."""
        todo, seen = [name], set()
        while todo:
            n = todo.pop(0)
            if not n or n in seen:
                continue
            seen.add(n)
            c = self.get(n)
            if c is None:
                continue
            yield c
            todo += [c.super] + c.interfaces

    def stubs(self):
        """Every stubbed method: [(class, method, descriptor, reason)]."""
        out = []
        for n, z in sorted(self.where.items()):
            data = z.read(n + ".class")
            if STUB not in data:
                continue
            for name, desc, _acc, reason in ClassFile(data).methods:
                if reason:
                    out.append((n, name, desc, reason))
        return out


# --- API signature files ----------------------------------------------------------


ANNOTATION = re.compile(r"@[\w.]+")
MEMBER = re.compile(r"^    (ctor|method|field|enum_constant) (.*);(?: // .*)?$")


def strip_annotations(s):
    """`s` without annotations (and their arguments)."""
    out, i = [], 0
    while i < len(s):
        m = ANNOTATION.match(s, i)
        if not m:
            if s[i] == '"':
                j = i + 1
                while j < len(s) and s[j] != '"':
                    j += 2 if s[j] == "\\" else 1
                out.append(s[i:j + 1])
                i = j + 1
                continue
            out.append(s[i])
            i += 1
            continue
        i = m.end()
        if i < len(s) and s[i] == "(":
            depth, quoted = 0, False
            while i < len(s):
                c = s[i]
                if quoted:
                    if c == "\\":
                        i += 1
                    elif c == '"':
                        quoted = False
                elif c == '"':
                    quoted = True
                elif c == "(":
                    depth += 1
                elif c == ")":
                    depth -= 1
                    if depth == 0:
                        i += 1
                        break
                i += 1
        while i < len(s) and s[i] == " ":
            i += 1
    return "".join(out)


def strip_generics(s):
    out, depth = [], 0
    for c in s:
        if c == "<":
            depth += 1
        elif c == ">":
            depth -= 1
        elif depth == 0:
            out.append(c)
    return "".join(out)


def api_members(path):
    """{class: [(kind, name, parameter types or None, value or None, line)]}."""
    out, pkg, cls = {}, None, None
    for line in Path(path).read_text(encoding="utf-8").splitlines():
        m = api_check.PACKAGE_RE.match(line)
        if m:
            pkg = m.group(1)
            continue
        m = api_check.CLASS_RE.match(line)
        if m and pkg:
            cls = pkg.replace(".", "/") + "/" + m.group(1).replace(".", "$")
            out.setdefault(cls, [])
            continue
        m = MEMBER.match(line)
        if not m or cls is None:
            continue
        kind, text = m.group(1), strip_annotations(m.group(2))
        if kind in ("ctor", "method"):
            head, _, rest = text.partition("(")
            params = strip_generics(rest[:rest.rindex(")")])
            params = [p.split("=")[0].strip() for p in params.split(",") if p.strip()]
            types = []
            for p in params:
                t = p.split()[0]
                dims = t.count("[]") + (1 if t.endswith("...") else 0)
                t = t.replace("[]", "").replace("...", "")
                # A name without a package is a primitive, java.lang's or a
                # type variable, whose erasure the file does not say.
                var = "." not in t and not t[0].islower()
                types.append((t.rsplit(".", 1)[-1] + "[]" * dims, var, dims))
            name = "<init>" if kind == "ctor" else strip_generics(head).split()[-1]
            out[cls].append((kind, name, types, None, line.strip()))
        else:
            decl, eq, value = text.partition(" = ")
            out[cls].append((kind, decl.split()[-1], None, value if eq else None, line.strip()))
    return out


def find_method(candidates, types):
    """Of [(name, descriptor, access, reason)], the one with these parameter
    types; a type variable matches any reference type."""
    loose = None
    for c in candidates:
        have = descriptor_params(c[1])
        if len(have) != len(types):
            continue
        if all(h == t for h, (t, _, _) in zip(have, types)):
            return c
        if all(h == t or (var and h.count("[]") >= dims and h not in PRIMITIVES.values())
               for h, (t, var, dims) in zip(have, types)):
            loose = loose or c
    return loose


def same_value(text, value):
    """Whether a signature file's constant is this ConstantValue."""
    if value is None:
        return False
    text = text.strip()
    if text.startswith('"'):
        try:
            return json.loads(text) == value
        except ValueError:
            return True  # an escape JSON does not have: there is a value
    if text in ("true", "false"):
        return value == (1 if text == "true" else 0)
    try:
        return int(text.rstrip("L"), 0) == value
    except (ValueError, TypeError):
        return True  # floating point and char notations: there is a value


# --- the check ----------------------------------------------------------------


def allowed():
    """{entry: reason} of api-stubbed.txt: `package.Class.member` (every
    overload) or `package.Class.*`, dotted names with $ for nested classes."""
    out = {}
    if ALLOWED.is_file():
        for line in ALLOWED.read_text(encoding="utf-8").splitlines():
            line = line.split("#", 1)[0].strip()
            if line:
                name, _, reason = line.partition(" ")
                if not reason.strip():
                    raise SystemExit(f"{ALLOWED.name}: {name} has no reason")
                out[name] = reason.strip()
    return out


def check(jars, files):
    """(findings of the public API, all stubbed methods)."""
    findings, seen = [], set()
    for f in files:
        for cls, members in api_members(f).items():
            c = jars.get(cls)
            if c is None:
                continue  # api_check.py reports missing classes
            lineage = list(jars.lineage(cls))
            # java.lang.Object's methods for an interface's lineage too.
            for kind, name, types, value, line in members:
                if (cls, line) in seen:
                    continue
                seen.add((cls, line))
                label = cls.replace("/", ".") + "." + name
                if types is not None:
                    found = None
                    for k in (lineage[:1] if kind == "ctor" else lineage):
                        found = find_method([m for m in k.methods if m[0] == name], types)
                        if found is None and kind == "ctor" and "$" in cls:
                            # An inner class's constructor takes the outer one.
                            found = find_method(
                                [(m[0], re.sub(r"^\(L[^;]*;", "(", m[1]), m[2], m[3])
                                 for m in k.methods if m[0] == name], types)
                        if found:
                            break
                    if found is None:
                        findings.append((label, "missing", line))
                    elif found[3]:
                        findings.append((label, "stubbed", f"{line} {found[3]}"))
                    continue
                field = next((k.fields[name] for k in lineage if name in k.fields), None)
                if field is None:
                    findings.append((label, "missing", line))
                elif value is not None and not same_value(value, field[1]):
                    findings.append((label, "constant", f"{line} is {field[1]}"))
    return findings


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--jar", action="append", type=Path)
    ap.add_argument("--report", type=Path)
    ap.add_argument("--list", action="store_true")
    args = ap.parse_args()
    paths = args.jar or (sorted(OUT.glob("*-classes.jar"))
                         + sorted((ROOT / "out" / "s1" / "java" / "classes").glob("*-classes.jar")))
    paths = [p for p in paths if p.name != "compile-only-classes.jar"]
    for p in paths:
        if not p.is_file():
            raise SystemExit(f"missing jar {p}")
    if not paths:
        raise SystemExit("no class jars")
    jars = Jars(paths)
    findings = check(jars, api_check.api_files())
    allow = allowed()
    used = set()
    unexpected = []
    for label, kind, what in findings:
        keys = [k for k in (label, label.rsplit(".", 1)[0] + ".*") if k in allow]
        used.update(keys)
        if not keys:
            unexpected.append((label, kind, what))
    unused = sorted(set(allow) - used)
    stubs = jars.stubs()
    public = {}
    for label, kind, _ in findings:
        public[kind] = public.get(kind, 0) + 1
    print(f"framework members: {len(stubs)} methods not built; of the public API: "
          f"{public.get('stubbed', 0)} methods not built, {public.get('missing', 0)} members "
          f"missing, {public.get('constant', 0)} constants without their value "
          f"({len(findings) - len(unexpected)} listed in {ALLOWED.name}, {len(unexpected)} not)")
    for label, kind, what in unexpected:
        print(f"  {kind} {label}: {what[:240]}")
    for k in unused:
        print(f"  {ALLOWED.name}: {k} matches nothing, remove it")
    if args.list:
        for c, m, d, r in stubs:
            print(f"  {c}.{m}{d}: {r}")
    if args.report:
        args.report.write_text(json.dumps({
            "public": [{"member": a, "kind": k, "detail": w, "listed": (a, k, w) not in unexpected}
                       for a, k, w in findings],
            "unused_entries": unused,
            "stubbed": [{"class": c.replace("/", "."), "method": m, "descriptor": d, "reason": r}
                        for c, m, d, r in stubs],
        }, indent=1), encoding="utf-8")
    return 1 if unexpected or unused else 0


if __name__ == "__main__":
    sys.exit(main())
