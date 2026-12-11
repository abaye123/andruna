#!/usr/bin/env python3
"""Checks that every class of the public SDK API is on the guest's boot class
path: an app that names a public class Andruna's framework jars do not have
ends with NoClassDefFoundError (for example android.graphics.ColorMatrix in
an Application.onCreate).

The public API is read from the API signature files (api/current.txt) that
api.toml lists: those of every module on the public SDK's boot class path.
The boot class path is the framework's jars (dex or
class jars) plus the core libraries.

A class that is deliberately not built is listed in api-absent.txt with the
reason; any other missing class fails the check.

Usage:
  api_check.py [--jar J]... [--report out.json] [--all]
    --jar      a jar of the boot class path (default: out/framework/*.jar
               without *-classes.jar, and the core jars of out/s1/java)
    --all      list the missing classes even when they are allowed
Exit status: 0 when nothing unexpected is missing, 1 otherwise.
"""

import argparse
import json
import re
import struct
import sys
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.dont_write_bytecode = True

AOSP = ROOT / "third_party" / "aosp"
OUT = ROOT / "out" / "framework"
CORE_JARS = [ROOT / "out" / "s1" / "java" / f"{j}.jar"
             for j in ("core-oj", "core-libart", "core-icu4j", "bouncycastle", "conscrypt", "okhttp")]

ALLOWED = HERE / "api-absent.txt"

# A class line: two spaces, annotations (@Deprecated, @FlaggedApi("flag"),
# ...), modifiers, the kind and the name ("Outer.Inner" for a nested class).
CLASS_RE = re.compile(
    r"^  (?! )(?:.*\s)?(?:public|protected)\s+(?:[a-z]+\s+)*"
    r"(?:class|interface|enum|@interface|record)\s+([\w.]+)")
FLAG_RE = re.compile(r'^  @FlaggedApi\("([\w.]+)"\)')
PACKAGE_RE = re.compile(r"^package ([\w.]+) \{")


def api_classes(path):
    """{binary name 'pkg/Outer$Inner': its @FlaggedApi flag or None} of an
    API signature file."""
    out = {}
    pkg = None
    for line in Path(path).read_text(encoding="utf-8").splitlines():
        m = PACKAGE_RE.match(line)
        if m:
            pkg = m.group(1)
            continue
        m = CLASS_RE.match(line)
        if m and pkg:
            f = FLAG_RE.match(line)
            out[pkg.replace(".", "/") + "/" + m.group(1).replace(".", "$")] = f and f.group(1)
    return out


def uleb128(data, off):
    result = shift = 0
    while True:
        b = data[off]
        off += 1
        result |= (b & 0x7F) << shift
        if b < 0x80:
            return result, off
        shift += 7


def dex_classes(data):
    """Binary names of the classes a dex file defines."""
    string_ids_size, string_ids_off, type_ids_size, type_ids_off = struct.unpack_from(
        "<IIII", data, 0x38)
    class_defs_size, class_defs_off = struct.unpack_from("<II", data, 0x60)
    out = set()
    for i in range(class_defs_size):
        (type_idx,) = struct.unpack_from("<I", data, class_defs_off + 32 * i)
        (string_idx,) = struct.unpack_from("<I", data, type_ids_off + 4 * type_idx)
        (data_off,) = struct.unpack_from("<I", data, string_ids_off + 4 * string_idx)
        n, start = uleb128(data, data_off)
        end = data.index(b"\0", start)
        desc = data[start:end].decode("utf-8", errors="replace")
        if desc.startswith("L") and desc.endswith(";"):
            out.add(desc[1:-1])
    return out


def jar_classes(path):
    out = set()
    with zipfile.ZipFile(path) as z:
        for n in z.namelist():
            if re.fullmatch(r"classes\d*\.dex", n):
                out |= dex_classes(z.read(n))
            elif n.endswith(".class") and not n.startswith("META-INF/"):
                out.add(n[:-len(".class")])
    return out


GITILES = "https://android.googlesource.com/platform"
API_CACHE = OUT / "api"


def download(url):
    """The body of url, asked for once."""
    import urllib.request
    with urllib.request.urlopen(url, timeout=120) as r:
        return r.read()


def api_files(fetch=download):
    """The API signature files api.toml lists: those of a project without a
    commit from third_party/aosp, the others fetched once per commit from
    gitiles into out/framework/api. build.py passes its own `fetch`, which
    asks again when gitiles throttles."""
    import base64
    import tomllib
    data = tomllib.loads((HERE / "api.toml").read_text(encoding="utf-8"))
    files = []
    for e in data["api"]:
        for f in e["files"]:
            if not e.get("commit"):
                files.append(AOSP / e["project"] / f)
                continue
            dest = API_CACHE / e["project"] / e["commit"] / f
            if not dest.is_file():
                url = f"{GITILES}/{e['project']}/+/{e['commit']}/{f}?format=TEXT"
                text = base64.b64decode(fetch(url))
                dest.parent.mkdir(parents=True, exist_ok=True)
                dest.write_bytes(text)
            files.append(dest)
    return files


def allowed():
    """{binary name or 'pkg/' prefix: reason} of api-absent.txt."""
    out = {}
    if not ALLOWED.is_file():
        return out
    for line in ALLOWED.read_text(encoding="utf-8").splitlines():
        line = line.split("#", 1)[0].strip()
        if not line:
            continue
        name, _, reason = line.partition(" ")
        out[name.replace(".", "/")] = reason.strip()
    return out


def is_allowed(name, allow):
    if name in allow:
        return True
    outer = name.split("$", 1)[0]
    if outer in allow:
        return True
    return any(k.endswith("/*") and name.startswith(k[:-1]) for k in allow)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--jar", action="append", type=Path)
    ap.add_argument("--api", action="append", type=Path, help="extra API signature file")
    ap.add_argument("--report", type=Path)
    ap.add_argument("--all", action="store_true")
    args = ap.parse_args()

    jars = args.jar or ([p for p in sorted(OUT.glob("framework*.jar"))
                         if not p.name.endswith("-classes.jar")] + CORE_JARS)
    have = set()
    for j in jars:
        if not j.is_file():
            raise SystemExit(f"missing jar {j}")
        have |= jar_classes(j)

    files = api_files() + (args.api or [])
    api = {}
    for f in files:
        if not f.is_file():
            raise SystemExit(f"missing API file {f}")
        for c, flag in api_classes(f).items():
            api.setdefault(c, flag)

    allow = allowed()
    missing = sorted(c for c in api if c not in have)
    unexpected = [c for c in missing if not is_allowed(c, allow)]
    by_pkg = {}
    for c in missing:
        by_pkg.setdefault(c.rsplit("/", 1)[0].replace("/", "."), []).append(c)
    print(f"public API classes: {len(api)} in {len(files)} files; on the boot class "
          f"path: {len(api) - len(missing)}; missing: {len(missing)} "
          f"({len(missing) - len(unexpected)} listed in {ALLOWED.name}, {len(unexpected)} not; "
          f"{sum(1 for c in missing if api[c])} of them @FlaggedApi)")
    for c in (missing if args.all else unexpected):
        print(f"  missing {c.replace('/', '.')}" + ("" if c in unexpected else " (allowed)"))
    if args.report:
        args.report.write_text(json.dumps({
            "api_files": [str(f) for f in files],
            "api_classes": len(api),
            "missing": missing,
            "unexpected": unexpected,
            "missing_by_package": {k: len(v) for k, v in sorted(by_pkg.items())},
            "missing_flagged": {c: api[c] for c in missing if api[c]},
        }, indent=1), encoding="utf-8")
    return 1 if unexpected else 0


if __name__ == "__main__":
    sys.exit(main())
