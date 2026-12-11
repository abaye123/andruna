#!/usr/bin/env python3
"""Java declarations of HIDL packages (the .hal files of hardware/interfaces)
for the framework's sources that name them: BatteryManager's constants,
GnssMeasurement's flags, MediaCas' HIDL fallback and others.

Soong runs hidl-gen. This generator writes the same names, types and values:

  constants   `-Ljava-constants`: the enums a package exports (@export), as
              android.hardware.<name>.V<x>_<y>.Constants
  types       enums (with the values of the enum they extend) and structs
  interfaces  the interface's methods, callbacks, Stub, castFrom, getService

What it does not write is the hwbinder transport (Proxy, parceling, Stub's
transactions): Andruna has no hwbinder and no HIDL service can be registered.
getService answers what libhidl answers on a device without the service: a
java.util.NoSuchElementException.

Usage:
  gen_hidl.py [-I ROOT]... OUT SPEC...
    SPEC   <file or directory with .hal files>=<what>: what is "constants",
           "enums" (only the enums, also those nested in interfaces) or "all"
    ROOT   a directory with packages below it as <package path>/<x.y>, with
           the prefix android.hardware (hardware/interfaces), where the
           packages that a file imports are found
"""

import re
import sys
from pathlib import Path

TOKEN = re.compile(
    r"\s+|//[^\n]*|/\*.*?\*/|(@[\d.]+(?:::[\w.]+)?|\"(?:[^\"\\]|\\.)*\"|"
    r"[A-Za-z_]\w*(?:\.[A-Za-z_]\w*)*(?:@[\d.]+(?:::[\w.]+)?)?|0[xX][0-9a-fA-F]+[uUlL]*|"
    r"\d+[uUlL]*|<<|>>(?!\s*\w+\s*;)|::|[{}()\[\]<>;:,=|&~+*/^-]|@)", re.S)

PRIMITIVES = {
    "bool": ("boolean", "Boolean", "false"), "int8_t": ("byte", "Byte", "0"),
    "uint8_t": ("byte", "Byte", "0"), "int16_t": ("short", "Short", "0"),
    "uint16_t": ("short", "Short", "0"), "int32_t": ("int", "Integer", "0"),
    "uint32_t": ("int", "Integer", "0"), "int64_t": ("long", "Long", "0L"),
    "uint64_t": ("long", "Long", "0L"), "float": ("float", "Float", "0.0f"),
    "double": ("double", "Double", "0.0"),
}
BITS = {"byte": 8, "short": 16, "int": 32, "long": 64}


class Type:
    """An enum, struct, typedef or interface."""

    def __init__(self, kind, name, package, outer=None):
        self.kind, self.name, self.package, self.outer = kind, name, package, outer
        self.parent = None  # an enum's or interface's super type (its text)
        self.values = []  # [(name, expression tokens or None)]
        self.fields = []  # [(type text, name)]
        self.methods = []  # [(name, [(type, name)], [(type, name)])]
        self.export = None  # @export's arguments
        self.nested = []

    @property
    def path(self):
        return f"{self.outer.path}.{self.name}" if self.outer else self.name

    @property
    def java(self):
        return f"{java_package(self.package)}.{self.path}"


def java_package(package):
    name, version = package.split("@")
    return f"{name}.V{version.replace('.', '_')}"


class Parser:
    def __init__(self, text, where):
        self.where = where
        self.t = []
        pos = 0
        while pos < len(text):
            m = TOKEN.match(text, pos)
            if not m:
                raise SystemExit(f"{where}: cannot read {text[pos:pos + 40]!r}")
            if m.group(1):
                self.t.append(m.group(1))
            pos = m.end()
        self.i = 0
        self.package = None
        self.imports, self.types = [], []

    def peek(self):
        return self.t[self.i] if self.i < len(self.t) else None

    def next(self, want=None):
        v = self.peek()
        if want is not None and v != want:
            raise SystemExit(f"{self.where}: {want!r} expected, {v!r} found "
                             f"({' '.join(self.t[self.i - 5:self.i + 5])})")
        self.i += 1
        return v

    def parse(self):
        while self.peek() is not None:
            if self.peek() == "package":
                self.next()
                self.package = self.next()
                self.next(";")
            elif self.peek() == "import":
                self.next()
                self.imports.append(self.next())
                self.next(";")
            else:
                self.types.append(self.declaration(None))
        return self

    def annotations(self):
        out = {}
        while self.peek() == "@":
            self.next()
            name = self.next()
            args = {}
            if self.peek() == "(":
                self.next()
                while self.peek() != ")":
                    key = self.next()
                    self.next("=")
                    if self.peek() == "{":
                        while self.next() != "}":
                            pass
                        args[key] = None
                    else:
                        args[key] = self.next().strip('"')
                    if self.peek() == ",":
                        self.next()
                self.next(")")
            out[name] = args
        return out

    def declaration(self, outer):
        notes = self.annotations()
        kind = self.next()
        if kind == "typedef":
            target = self.type()
            t = Type("typedef", self.next(), self.package, outer)
            t.parent = target
            self.next(";")
            return t
        if kind not in ("enum", "struct", "union", "safe_union", "interface"):
            raise SystemExit(f"{self.where}: declaration {kind!r} not known")
        t = Type(kind, self.next(), self.package, outer)
        t.export = notes.get("export")
        if self.peek() in (":", "extends"):
            self.next()
            t.parent = self.next()
        self.next("{")
        while self.peek() != "}":
            if kind == "enum":
                self.annotations()
                name, expr = self.next(), None
                if self.peek() == "=":
                    self.next()
                    expr = []
                    while self.peek() not in (",", "}"):
                        expr.append(self.next())
                t.values.append((name, expr))
                if self.peek() == ",":
                    self.next()
            elif self.nested_declaration():
                t.nested.append(self.declaration(t))
            elif kind == "interface":
                self.annotations()
                if self.peek() == "oneway":
                    self.next()
                name = self.next()
                args, results = self.parameters(), []
                if self.peek() == "generates":
                    self.next()
                    results = self.parameters()
                self.next(";")
                t.methods.append((name, args, results))
            else:
                ty = self.type()
                t.fields.append((ty, self.next()))
                # An array's size after the name is not HIDL.
                self.next(";")
        self.next("}")
        if self.peek() == ";":
            self.next()
        return t

    def nested_declaration(self):
        i = self.i
        self.annotations()
        kind = self.peek()
        self.i = i
        return kind in ("enum", "struct", "union", "safe_union", "typedef")

    def parameters(self):
        self.next("(")
        out = []
        while self.peek() != ")":
            ty = self.type()
            out.append((ty, self.next()))
            if self.peek() == ",":
                self.next()
        self.next(")")
        return out

    def type(self):
        """A type as ("name", text), ("vec" or "bitfield", type) or
        ("array", type)."""
        name = self.next()
        if self.peek() == "<":
            self.next()
            inner = self.type()
            if self.peek() == ">>":
                self.t[self.i:self.i + 1] = [">", ">"]
            self.next(">")
            ty = (name, inner)
        else:
            ty = ("name", name)
        while self.peek() == "[":
            while self.next() != "]":
                pass
            ty = ("array", ty)
        return ty


class Packages:
    def __init__(self, roots):
        self.roots, self.loaded = roots, {}

    def load(self, package):
        """{name: Type} of a package, with its imports by file."""
        if package in self.loaded:
            return self.loaded[package]
        name, version = package.split("@")
        types = self.loaded[package] = {}
        for prefix, root in self.roots:
            d = root / name.removeprefix(prefix).strip(".").replace(".", "/") / version
            if name.startswith(prefix) and d.is_dir():
                for f in sorted(d.glob("*.hal")):
                    p = Parser(f.read_text(encoding="utf-8"), f).parse()
                    for t in p.types:
                        t.imports = p.imports
                        types[t.name] = t
                return types
        raise SystemExit(f"package {package} not found")

    def resolve(self, text, scope):
        """The Type that `text` names inside the type `scope`."""
        m = re.match(r"^([\w.]+)?@([\d.]+)::([\w.]+)$", text)
        if m:
            package = f"{m.group(1) or scope.package.split('@')[0]}@{m.group(2)}"
            return self.member(self.load(package), m.group(3))
        t = scope
        while t is not None:
            for n in t.nested:
                if n.name == text.split(".")[0]:
                    return self.member({n.name: n}, text)
            if t.kind == "interface" and t.parent:
                found = self.resolve_in(self.resolve(t.parent, self.top(t)), text)
                if found:
                    return found
            t = t.outer
        own = self.member(self.load(scope.package), text)
        if own:
            return own
        for i in self.top(scope).imports:
            full = i if not i.startswith("@") else scope.package.split("@")[0] + i
            if "@" not in full:
                continue
            package, _, name = full.partition("::")
            if name in ("", "types") or name.split(".")[0] == text.split(".")[0]:
                found = self.member(self.load(package), text)
                if found:
                    return found
        return None

    def resolve_in(self, t, text):
        while t is not None:
            found = self.member({n.name: n for n in t.nested}, text)
            if found:
                return found
            t = self.resolve(t.parent, self.top(t)) if t.parent else None
        return None

    @staticmethod
    def top(t):
        while t.outer:
            t = t.outer
        return t

    @staticmethod
    def member(types, path):
        first, *rest = path.split(".")
        t = types.get(first)
        for r in rest:
            t = t and next((n for n in t.nested if n.name == r), None)
        return t

    # --- Java ---

    def enum_values(self, t):
        """[(name, value, declared here)] and the Java type of an enum, with
        those of the enum it extends first."""
        if t.parent in PRIMITIVES:
            base, out = PRIMITIVES[t.parent][0], []
        else:
            parent = self.resolve(t.parent, t.outer or t) if t.parent else None
            if parent is None:
                raise SystemExit(f"{t.java}: {t.parent} not found")
            base, out = self.enum_values(parent)
            out = [(n, v, False) for n, v, _ in out]
        for name, expr in t.values:
            known = {n: v for n, v, _ in out}
            if expr is None:
                value = out[-1][1] + 1 if out else 0
            else:
                parts = []
                for tok in expr:
                    if re.match(r"^\d|^0[xX]", tok):
                        parts.append(str(int(tok.rstrip("uUlL"), 0)))
                    elif re.match(r"^[A-Za-z_]", tok):
                        if tok in known:
                            parts.append(str(known[tok]))
                        else:
                            e = self.resolve(tok, t)
                            if e is None:
                                raise SystemExit(f"{t.java}.{name}: {tok} not known")
                            parts.append(("enum", e))
                    else:
                        parts.append(tok)
                text, i = "", 0
                while i < len(parts):
                    if isinstance(parts[i], tuple):  # Enum:VALUE
                        values = {n: v for n, v, _ in self.enum_values(parts[i][1])[1]}
                        text += f" {values[expr[i + 2]]} "
                        i += 3
                        continue
                    text += f" {parts[i]} "
                    i += 1
                value = int(eval(text, {"__builtins__": {}}))
            out.append((name, value, True))
        return base, out

    def java_type(self, ty, scope):
        """(Java type, boxed, initial value)."""
        kind, inner = ty
        if kind == "name":
            if inner in PRIMITIVES:
                return PRIMITIVES[inner]
            if inner == "string":
                return "String", "String", "new String()"
            t = self.resolve(inner, scope)
            if t is None:
                raise SystemExit(f"{scope.java}: type {inner} not found")
            if t.kind == "typedef":
                return self.java_type(t.parent, t.outer or t)
            if t.kind == "enum":
                base = self.enum_values(t)[0]
                return next(v for v in PRIMITIVES.values() if v[0] == base)
            if t.kind == "struct":
                return t.java, t.java, f"new {t.java}()"
            if t.kind == "interface":
                return t.java, t.java, "null"
            raise SystemExit(f"{scope.java}: {t.kind} {t.java} is not supported")
        if kind == "bitfield":
            return self.java_type(inner, scope)
        if kind == "vec":
            boxed = self.java_type(inner, scope)[1]
            j = f"java.util.ArrayList<{boxed}>"
            return j, j, f"new {j}()"
        raise SystemExit(f"{scope.java}: type {kind} is not supported")

    def literal(self, value, base):
        bits = BITS[base]
        value &= (1 << bits) - 1
        if value >= 1 << (bits - 1):
            value -= 1 << bits
        return f"{value}L" if base == "long" else str(value)

    def enum(self, t, pad, static):
        base, values = self.enum_values(t)
        out = [f"{pad}public {static}final class {t.name} {{"]
        out += [f"{pad}    public static final {base} {n} = {self.literal(v, base)};"
                for n, v, _ in values]
        out.append(f"{pad}    public static final String toString({base} o) {{")
        seen = set()
        for n, v, _ in values:
            lit = self.literal(v, base)
            if lit not in seen:
                seen.add(lit)
                out.append(f"{pad}        if (o == {n}) return \"{n}\";")
        out += [f"{pad}        return \"0x\" + Long.toHexString(o);", f"{pad}    }}", f"{pad}}}"]
        return out

    def struct(self, t, pad, static):
        out = [f"{pad}public {static}final class {t.name} {{"]
        fields = [(self.java_type(ty, t), n) for ty, n in t.fields]
        out += [f"{pad}    public {j[0]} {n} = {j[2]};" for j, n in fields]
        same = " && ".join(f"java.util.Objects.deepEquals({n}, other.{n})" for _, n in fields)
        names = ", ".join(n for _, n in fields)
        text = " + \", \" + ".join(f"\".{n} = \" + {n}" for _, n in fields)
        out += [f"{pad}    @Override", f"{pad}    public final boolean equals(Object o) {{",
                f"{pad}        if (this == o) return true;",
                f"{pad}        if (!(o instanceof {t.java})) return false;",
                f"{pad}        {t.java} other = ({t.java}) o;",
                f"{pad}        return {same or 'true'};", f"{pad}    }}",
                f"{pad}    @Override", f"{pad}    public final int hashCode() {{",
                f"{pad}        return java.util.Objects.hash({names});", f"{pad}    }}",
                f"{pad}    @Override", f"{pad}    public final String toString() {{",
                f"{pad}        return \"{{\" + {text or chr(34) * 2} + \"}}\";", f"{pad}    }}"]
        out += self.nested(t, pad + "    ", "static ", False)
        return out + [f"{pad}}}"]

    def nested(self, t, pad, static, enums_only):
        out = []
        for n in t.nested:
            if n.kind == "enum":
                out += self.enum(n, pad, static)
            elif n.kind == "struct" and not enums_only:
                out += self.struct(n, pad, static)
            elif n.kind not in ("typedef", "struct") and not enums_only:
                raise SystemExit(f"{n.java}: {n.kind} is not supported")
        return out

    def interface(self, t, enums_only):
        if enums_only:
            return ([f"public interface {t.name} {{"] + self.nested(t, "    ", "static ", True)
                    + ["}"])
        parent = self.resolve(t.parent, t) if t.parent else None
        out = [f"public interface {t.name} extends "
               f"{parent.java if parent else 'android.os.IHwInterface'} {{",
               f"    String kInterfaceName = \"{t.package}::{t.name}\";",
               "    @Override",
               "    android.os.IHwBinder asBinder();"]
        over = ["    @Override"] if parent else []
        out += over + ["    boolean linkToDeath(android.os.IHwBinder.DeathRecipient recipient, "
                       "long cookie) throws android.os.RemoteException;"]
        out += over + ["    boolean unlinkToDeath(android.os.IHwBinder.DeathRecipient recipient) "
                       "throws android.os.RemoteException;"]
        out += [f"    static {t.name} castFrom(android.os.IHwInterface iface) {{",
                f"        return iface instanceof {t.name} ? ({t.name}) iface : null;", "    }",
                f"    static {t.name} getService(String serviceName, boolean retry) "
                f"throws android.os.RemoteException {{",
                "        // No hwbinder: no HIDL service is registered.",
                "        throw new java.util.NoSuchElementException(",
                "                kInterfaceName + \"/\" + serviceName);", "    }",
                f"    static {t.name} getService(boolean retry) throws android.os.RemoteException {{",
                "        return getService(\"default\", retry);", "    }",
                f"    static {t.name} getService() throws android.os.RemoteException {{",
                "        return getService(\"default\");", "    }",
                f"    static {t.name} getService(String serviceName) "
                f"throws android.os.RemoteException {{",
                "        return getService(serviceName, false);", "    }"]
        for name, args, results in t.methods:
            params = [f"{self.java_type(ty, t)[0]} {n}" for ty, n in args]
            ret = "void"
            if len(results) == 1:
                ret = self.java_type(results[0][0], t)[0]
            elif results:
                values = ", ".join(f"{self.java_type(ty, t)[0]} {n}" for ty, n in results)
                out += ["    @java.lang.FunctionalInterface",
                        f"    interface {name}Callback {{",
                        f"        void onValues({values});", "    }"]
                params.append(f"{name}Callback _hidl_cb")
            out.append(f"    {ret} {name}({', '.join(params)}) throws android.os.RemoteException;")
        out += self.nested(t, "    ", "static ", False)
        # An implementation in this process; nothing can send it to another.
        out += [f"    abstract class Stub implements {t.name} {{",
                "        @Override", "        public android.os.IHwBinder asBinder() {",
                "            return null;", "        }",
                "        @Override",
                "        public final boolean linkToDeath("
                "android.os.IHwBinder.DeathRecipient recipient, long cookie) {",
                "            return true;", "        }",
                "        @Override",
                "        public final boolean unlinkToDeath("
                "android.os.IHwBinder.DeathRecipient recipient) {",
                "            return true;", "        }", "    }"]
        return out + ["}"]

    def constants(self, types):
        out = ["public class Constants {"]
        for t in types:
            if t.kind != "enum" or t.export is None:
                continue
            base, values = self.enum_values(t)
            if t.export.get("export_parent") == "false":
                values = [v for v in values if v[2]]
            prefix = t.export.get("value_prefix", "")
            suffix = t.export.get("value_suffix", "")
            name = t.export.get("name", t.name)
            pad = "    "
            if name:
                out.append(f"    public final class {name} {{")
                pad = "        "
            else:
                out.append(f"    // Values declared in {t.name} follow.")
            out += [f"{pad}public static final {base} {prefix}{n}{suffix} = "
                    f"{self.literal(v, base)};" for n, v, _ in values]
            if name:
                out.append("    }")
        return out + ["}"]


def emit(out, package, name, lines):
    pkg = java_package(package)
    d = out / Path(*pkg.split("."))
    d.mkdir(parents=True, exist_ok=True)
    (d / f"{name}.java").write_text(
        "\n".join([f"// Generated by aosp/framework/gen_hidl.py from {package}; do not edit.",
                   f"package {pkg};", ""] + lines) + "\n", encoding="utf-8", newline="\n")


def main(argv):
    roots, rest = [], []
    args = iter(argv)
    for a in args:
        if a == "-I":
            roots.append(("android.hardware", Path(next(args))))
        else:
            rest.append(a)
    if len(rest) < 2:
        raise SystemExit(__doc__)
    out, packages, made = Path(rest[0]), Packages(roots), 0
    for spec in rest[1:]:
        path, _, what = spec.rpartition("=")
        path = Path(path)
        files = sorted(path.glob("*.hal")) if path.is_dir() else [path]
        if not files:
            raise SystemExit(f"{path}: no .hal files")
        names, package = [], None
        for f in files:
            p = Parser(f.read_text(encoding="utf-8"), f).parse()
            package = p.package
            names += [t.name for t in p.types]
        types = [packages.load(package)[n] for n in names]
        if what == "constants":
            emit(out, package, "Constants", packages.constants(types))
            made += 1
            continue
        for t in types:
            lines = None
            if t.kind == "enum":
                lines = packages.enum(t, "", "")
            elif t.kind == "struct" and what == "all":
                lines = packages.struct(t, "", "")
            elif t.kind == "interface":
                lines = packages.interface(t, what == "enums")
            elif t.kind != "typedef" and what == "all":
                raise SystemExit(f"{t.java}: {t.kind} is not supported")
            if lines:
                emit(out, package, t.name, lines)
                made += 1
    print(f"hidl: {made} classes")


if __name__ == "__main__":
    main(sys.argv[1:])
