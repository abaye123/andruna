#!/usr/bin/env python3
"""Incremental framework.jar for development (ADR 0103), called by
`cargo xtask guest-dev framework-java`.

The farm's framework-java stage ships the framework's classes
(framework-classes.jar and the -classes.jar of the other framework jars)
next to the dex jars. This script compiles only the given Java sources
against those classes and replaces, in a copy of the farm's jars, every
class that came from those sources (inner classes included) with the new
ones; then it dexes only the jars that changed. It does what
aosp/framework/build.py does for one file: the absent-module rewrite
(absent.py) and the repair rounds (repair.py) apply to the given sources.

What it cannot see, and what therefore still needs the farm (or
aosp/framework/build.py) before merging: a change that breaks other
classes (they are not recompiled), new generated sources (AIDL, aconfig,
resources), and classes of compile-only stubs that are not in
aosp/framework/stubs.

Usage: python java_dev.py --farm <farm jars> --boot-module out/framework/boot-module
       --s1 out/s1 --work <dir> --files <list file>
Output: <work>/out/<jar>.jar and <jar>-classes.jar for every jar that
changed.
"""

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import time
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
FRAMEWORK = ROOT / "aosp" / "framework"
sys.path.insert(0, str(FRAMEWORK))
sys.path.insert(0, str(ROOT / "spikes" / "s1" / "java"))
sys.dont_write_bytecode = True
from build_boot import class_source_file  # noqa: E402

JARS = ("framework", "framework-location", "framework-telecom", "framework-connectivity-t")
PACKAGE = re.compile(r"^\s*package\s+([\w.]+)\s*;", re.M)


def log(msg):
    print(f"java-dev: {msg}", flush=True)


def sha(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for b in iter(lambda: f.read(1 << 20), b""):
            h.update(b)
    return h.hexdigest()


def source_key(path, text=None):
    """'pkg/dir/File.java' of a source file, from its package declaration."""
    if text is None:
        text = Path(path).read_text(encoding="utf-8", errors="replace")
    m = PACKAGE.search(text)
    pkg = m.group(1) if m else ""
    return (pkg.replace(".", "/") + "/" if pkg else "") + Path(path).name


def class_key(data):
    """The source key and the entry name of a class file."""
    name, src = class_source_file(data)
    pkg = name.rsplit("/", 1)[0] + "/" if "/" in name else ""
    return pkg + (src or name.split("/")[-1].split("$")[0] + ".java"), name + ".class"


def index(farm, work):
    """{source key: jar name} of the farm's classes jars, cached by their
    SHA-256."""
    jars = [farm / f"{j}-classes.jar" for j in JARS if (farm / f"{j}-classes.jar").is_file()]
    stamp = ";".join(f"{j.name}={sha(j)}" for j in jars)
    cache = work / "index.json"
    if cache.is_file():
        c = json.loads(cache.read_text(encoding="utf-8"))
        if c.get("stamp") == stamp:
            return c["keys"]
    t = time.time()
    keys = {}
    for j in jars:
        name = j.name[:-len("-classes.jar")]
        with zipfile.ZipFile(j) as z:
            for n in z.namelist():
                if n.endswith(".class"):
                    keys.setdefault(class_key(z.read(n))[0], name)
    cache.write_text(json.dumps({"stamp": stamp, "keys": keys}), encoding="utf-8")
    log(f"indexed {len(keys)} sources of {len(jars)} jars in {time.time() - t:.1f} s")
    return keys


def boot_exports(module, work):
    """--add-exports for every package of the boot module (as build.py)."""
    cache = work / "exports.json"
    stamp = str((module / ".complete").stat().st_mtime) if (module / ".complete").exists() else ""
    if cache.is_file():
        c = json.loads(cache.read_text(encoding="utf-8"))
        if c.get("stamp") == stamp and stamp:
            return c["args"]
    pkgs = set()
    for p in module.rglob("*.class"):
        pkg = p.parent.relative_to(module).as_posix().replace("/", ".")
        if pkg and pkg != ".":
            pkgs.add(pkg)
    args = []
    for pkg in sorted(pkgs):
        args += ["--add-exports", f"java.base/{pkg}=ALL-UNNAMED"]
    cache.write_text(json.dumps({"stamp": stamp, "args": args}), encoding="utf-8")
    return args


def write_argfile(path, args):
    with open(path, "w", encoding="utf-8", newline="\n") as f:
        for a in args:
            f.write('"' + str(a).replace("\\", "/") + '"\n')


def javac(work, out_jar, common, files, heap):
    args = common + [str(f) for f in files]
    write_argfile(work / "javac.args", args)
    r = subprocess.run(["java", f"-Xmx{heap}", FRAMEWORK / "JarJavac.java", out_jar,
                        f"@{work / 'javac.args'}"], capture_output=True, text=True)
    text = r.stdout + r.stderr
    (work / "javac.log").write_text(text, encoding="utf-8")
    return r.returncode == 0, text


def stubs_jar(work, common, heap):
    """aosp/framework/stubs compiled once (per content) into a jar that
    comes after the framework's classes on the class path, so that a class
    the framework builds wins over its stub."""
    files = sorted((FRAMEWORK / "stubs").rglob("*.java"))
    h = hashlib.sha256()
    for f in files:
        h.update(f.as_posix().encode() + b"\0" + f.read_bytes())
    stamp = h.hexdigest()
    jar = work / "stubs-classes.jar"
    done = work / "stubs.sha256"
    if jar.is_file() and done.is_file() and done.read_text() == stamp:
        return jar
    ok, text = javac(work, jar, common + ["-implicit:class"], files, heap)
    if not ok:
        errors = [ln for ln in text.splitlines() if ": error: " in ln]
        log(f"the compile-only stubs do not compile on their own ({len(errors)} errors); "
            "continuing without them")
        return None
    done.write_text(stamp)
    return jar


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--farm", type=Path, required=True,
                    help="the farm's framework jars and classes jars")
    ap.add_argument("--boot-module", type=Path, required=True,
                    help="out/framework/boot-module of the farm")
    ap.add_argument("--s1", type=Path, required=True, help="out/s1 (boot class path)")
    ap.add_argument("--work", type=Path, required=True)
    ap.add_argument("--files", type=Path, required=True, help="file with one source per line")
    a = ap.parse_args()
    t0 = time.time()
    farm, work = a.farm, a.work
    work.mkdir(parents=True, exist_ok=True)
    out = work / "out"
    if out.is_dir():
        shutil.rmtree(out)
    out.mkdir()
    heap = os.environ.get("ANDRUNA_JAVAC_HEAP", "2g")
    sources = [Path(s.strip()) for s in a.files.read_text(encoding="utf-8").splitlines() if s.strip()]
    for s in sources:
        if not s.is_file():
            sys.exit(f"java-dev: {s} does not exist")

    keys = index(farm, work)
    module = a.boot_module
    if not module.is_dir():
        sys.exit(f"java-dev: {module} is missing (farm stage framework-java)")
    provider = [a.s1 / "java" / "classes" / f"{j}-classes.jar" for j in ("bouncycastle", "conscrypt", "okhttp")]
    base_cp = [farm / f"{j}-classes.jar" for j in JARS if (farm / f"{j}-classes.jar").is_file()]
    common = [
        "-encoding", "UTF-8", "-source", "21", "-target", "21", "--system=none",
        "--module-path", module, "--add-modules", "java.base",
        "--add-reads", "java.base=ALL-UNNAMED",
    ] + boot_exports(module, work) + [
        "-XDstringConcat=inline", "-g", "-nowarn", "-Xlint:none", "-Xmaxerrs", "1000",
        "-proc:none", "-sourcepath", "",
    ]
    t = time.time()
    stubs = stubs_jar(work, common + ["-classpath", os.pathsep.join(map(str, base_cp + provider))],
                      heap)
    cp = base_cp + ([stubs] if stubs else []) + provider
    common += ["-classpath", os.pathsep.join(str(c) for c in cp), "-implicit:none"]
    prep = time.time() - t

    # The absent-module rewrite of build.py, against the farm's classes.
    import absent
    import repair

    def is_absent(q):
        return keys.get(q.replace(".", "/") + ".java") is None

    def is_built_type(q):
        """Whether a referenced type is in a jar the process has (as
        build.py: the framework's classes, the boot class path)."""
        parts = q.split(".")
        for n in range(len(parts), 0, -1):
            path = "/".join(parts[:n])
            if path + ".java" in keys or (module / (path + ".class")).is_file():
                return True
        return (module / "java" / "lang" / (parts[-1] + ".class")).is_file()

    edited = work / "src"
    if edited.is_dir():
        shutil.rmtree(edited)
    explicit, changed_keys = [], {}
    for s in sources:
        text = s.read_text(encoding="utf-8", errors="replace")
        key = source_key(s, text)
        changed_keys[key] = keys.get(key, "framework")
        new, _ = absent.transform(text, is_absent, is_built_type)
        if new is not None and new != text:
            dest = edited / key
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_text(new, encoding="utf-8", newline="\n")
            explicit.append(dest)
        else:
            explicit.append(s)

    # javac, with the repair rounds of build.py on the given sources.
    t = time.time()
    classes = work / "classes.jar"
    removed = []
    for rnd in range(10):
        ok, text = javac(work, classes, common, explicit, heap)
        if ok:
            break
        errs = {}
        for path, line, col, msg in repair.parse_errors(text):
            errs.setdefault(os.path.normcase(os.path.abspath(path)), []).append((line, col, msg))
        changed = 0
        for i, f in enumerate(explicit):
            el = errs.get(os.path.normcase(os.path.abspath(f)))
            if not el:
                continue
            src = Path(f).read_text(encoding="utf-8", errors="replace")
            new, done, _ = repair.repair(src, el)
            removed += [d for d, _ in done]
            if new is None or new == src:
                continue
            dest = edited / source_key(f, src)
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_text(new, encoding="utf-8", newline="\n")
            explicit[i] = dest
            changed += 1
        if not changed:
            errors = [ln for ln in text.splitlines() if ": error: " in ln]
            print("\n".join(errors[:40]))
            sys.exit(f"java-dev: javac failed with {len(errors)} errors; log in {work / 'javac.log'}")
    else:
        sys.exit("java-dev: javac still fails after 10 repair rounds")
    javac_secs = time.time() - t
    if removed:
        log(f"repair.py left out {len(removed)} members that do not compile: "
            + ", ".join(removed[:10]))

    # New classes by jar; every class of a changed source is replaced.
    new_by_jar = {}
    with zipfile.ZipFile(classes) as z:
        for n in z.namelist():
            if not n.endswith(".class"):
                continue
            data = z.read(n)
            key, entry = class_key(data)
            if key not in changed_keys:
                continue
            new_by_jar.setdefault(changed_keys[key], []).append((entry, data))
    s1 = a.s1
    d8_jar = s1 / "tools" / "build-tools-37" / "android-37.0" / "lib" / "d8.jar"
    if not d8_jar.is_file():
        sys.path.insert(0, str(ROOT / "spikes" / "s1" / "java"))
        import build_boot
        build_boot.ensure_build_tools()
    libs = [s1 / "java" / f"{j}.jar" for j in ("core-oj", "core-libart", "core-icu4j",
                                                 "bouncycastle", "conscrypt", "okhttp")]

    def d8(inputs, output, classpath=(), intermediate=False):
        cmd = ["java", "-Xmx2g", "-cp", d8_jar, "com.android.tools.r8.D8", "--release",
               "--android-platform-build", "--min-api", "36", "--output", output]
        if intermediate:
            cmd += ["--intermediate", "--file-per-class-file"]
        for j in libs:
            cmd += ["--lib", j]
        for c in classpath:
            cmd += ["--classpath", c]
        r = subprocess.run([str(c) for c in list(cmd) + list(inputs)], capture_output=True,
                           text=True)
        if r.returncode != 0:
            print(r.stdout + r.stderr)
            sys.exit(f"java-dev: d8 failed for {output}")

    for jar in sorted(set(changed_keys.values())):
        gone_keys = {k for k, j in changed_keys.items() if j == jar}
        base = farm / f"{jar}-classes.jar"
        entries, gone = [], set()
        if base.is_file():
            with zipfile.ZipFile(base) as z:
                for n in z.namelist():
                    data = z.read(n)
                    if n.endswith(".class") and class_key(data)[0] in gone_keys:
                        gone.add(n)
                        continue
                    entries.append((n, data))
        added = new_by_jar.get(jar, [])
        entries += added
        cj = out / f"{jar}-classes.jar"
        with zipfile.ZipFile(cj, "w", zipfile.ZIP_DEFLATED) as z:
            for name, data in sorted(entries):
                z.writestr(zipfile.ZipInfo(name, date_time=(2008, 1, 1, 0, 0, 0)), data)
        log(f"{jar}: {len(gone)} classes replaced by {len(added)}")

        # Dex: the farm's classes as one dex file per class, kept per farm
        # jar; the changed classes dexed alone; then the per-class dex files
        # merged, which is about three times faster than dexing the jar.
        t = time.time()
        others = [c for c in base_cp + ([stubs] if stubs else [])
                  if c.name != f"{jar}-classes.jar"]
        cache = work / "dex-cache" / f"{jar}-{sha(base)[:16]}.zip" if base.is_file() else None
        if cache is not None and not cache.is_file():
            cache.parent.mkdir(parents=True, exist_ok=True)
            for old in cache.parent.glob(f"{jar}-*.zip"):
                old.unlink()
            log(f"{jar}: dexing the farm's classes once per class (cached)")
            tmp = cache.with_suffix(".partial.zip")
            d8([base], tmp, others, intermediate=True)
            tmp.replace(cache)
        piece = work / f"{jar}-changed.zip"
        if piece.exists():
            piece.unlink()
        changed_jar = work / f"{jar}-changed-classes.jar"
        with zipfile.ZipFile(changed_jar, "w") as z:
            for name, data in added:
                z.writestr(name, data)
        merged_in = work / f"{jar}-dex-input.zip"
        with zipfile.ZipFile(merged_in, "w", zipfile.ZIP_STORED) as zo:
            if added:
                d8([changed_jar], piece, [base] + others, intermediate=True)
                with zipfile.ZipFile(piece) as zp:
                    for info in zp.infolist():
                        zo.writestr(info, zp.read(info))
            drop = {g[:-len(".class")] + ".dex" for g in gone}
            if cache is not None:
                with zipfile.ZipFile(cache) as zc:
                    for info in zc.infolist():
                        if info.filename not in drop:
                            zo.writestr(info, zc.read(info))
        dex = out / f"{jar}.dex.jar"
        d8([merged_in], dex)
        # The farm jar's other entries (resources) after the new dex files.
        final = out / f"{jar}.jar"
        with zipfile.ZipFile(dex) as zd, zipfile.ZipFile(final, "w", zipfile.ZIP_DEFLATED) as zo:
            for n in zd.namelist():
                zo.writestr(zd.getinfo(n), zd.read(n))
            farm_jar = farm / f"{jar}.jar"
            if farm_jar.is_file():
                with zipfile.ZipFile(farm_jar) as zf:
                    for info in zf.infolist():
                        if not re.fullmatch(r"classes\d*\.dex", info.filename):
                            zo.writestr(info, zf.read(info))
        dex.unlink()
        log(f"{jar}.jar: dex {time.time() - t:.1f} s")
    log(f"done in {time.time() - t0:.1f} s (setup {prep:.1f} s, javac {javac_secs:.1f} s)")


if __name__ == "__main__":
    main()
