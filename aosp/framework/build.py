#!/usr/bin/env python3
"""Builds the Android framework's Java side for Andruna: framework-res.apk
(aapt2) and framework.jar (aidl, javac, d8), from frameworks/base at the
pinned tag. See docs/plan/phase2/framework-build.md.

What Soong does for `framework-minus-apex` (frameworks/base/Android.bp) and
`framework-res` (core/res/Android.bp), and what this script does instead:

- Sources. The universe is Soong's filegroup `framework-non-updatable-sources`
  resolved with aosp/tools/blueprint.py over frameworks/base and
  frameworks/native. Filegroups of projects that are not fetched (hardware
  interfaces, packages/modules/*, frameworks/av, system/*) are left out and
  listed in the build report.
- framework.jar is the transitive closure of the classes named in
  roots.txt: javac compiles the roots and, through -sourcepath and
  -implicit:class, every class they reference, recursively. A class that
  nothing in the closure references is not in the jar. The jar grows by
  adding roots (system_server needs far more of the framework than an app
  process at this step).
- Generated sources: AIDL (aidl built by aosp/tools/build_host.py), aconfig
  flag classes (gen_aconfig.py: every flag at its declared default, which is
  disabled), event log tags (gen_logtags.py), android.R and
  com.android.internal.R and android.Manifest from framework-res (aapt2),
  MessageQueue.java (Soong's messagequeue-gen, default variant).
- Compile-only stubs (stubs/) stand in for classes of projects that are not
  fetched. They are used by javac like Soong's `libs` and are never packaged.

Usage: python aosp/framework/build.py [--arch x64|arm64] [--skip-res]

Inputs: third_party/aosp (cargo xtask fetch), the boot class path classes
of spikes/s1/java/build_boot.py (out/s1/java/classes/boot and the core
jars), aidl (out/host/<host arch>/bin/aidl.exe) and the Android SDK
build-tools that build_boot.py downloads (d8, aapt2; ADR 0023).

Outputs (out/framework/): framework.jar, framework-res.apk, report.json.
"""

import argparse
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import time
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(ROOT / "aosp" / "tools"))
sys.dont_write_bytecode = True
import blueprint  # noqa: E402

AOSP = Path(os.environ.get("ANDRUNA_AOSP_DIR", ROOT / "third_party" / "aosp"))
FW = AOSP / "frameworks" / "base"
NATIVE = AOSP / "frameworks" / "native"
MODULES_UTILS = AOSP / "frameworks" / "libs" / "modules-utils"
OUT = ROOT / "out" / "framework"
S1 = ROOT / "out" / "s1"
BOOT_CLASSES = S1 / "java" / "classes" / "boot"
BOOT_JARS = [S1 / "java" / f"{j}.jar" for j in ("core-oj", "core-libart", "core-icu4j")]
# The boot class path's security providers after the core libraries
# (com.android.org.conscrypt.TrustedCertificateStore and the rest of
# Conscrypt's platform API, Bouncy Castle): the framework compiles against
# their classes, as Soong's framework-minus-apex does against the ART
# module's conscrypt and bouncycastle stubs, and never packages them.
PROVIDER_CLASSES = [S1 / "java" / "classes" / f"{j}-classes.jar" for j in ("bouncycastle", "conscrypt", "okhttp")]
PROVIDER_JARS = [S1 / "java" / f"{j}.jar" for j in ("bouncycastle", "conscrypt", "okhttp")]
BUILD_TOOLS = S1 / "tools" / "build-tools-37" / "android-37.0"
D8_JAR = BUILD_TOOLS / "lib" / "d8.jar"
AAPT2 = Path(os.environ.get("ANDRUNA_AAPT2", BUILD_TOOLS / "aapt2.exe"))

JAVA_VERSION = "21"
MIN_API = "36"


def host_arch():
    m = platform.machine().lower()
    return "arm64" if m in ("arm64", "aarch64") else "x64"


AIDL = Path(os.environ.get("ANDRUNA_AIDL", ROOT / "out" / "host" / host_arch() / "bin" / "aidl.exe"))


def log(msg):
    print(msg, flush=True)


def run(cmd, **kw):
    cmd = [str(c) for c in cmd]
    line = " ".join(cmd)
    log("+ " + (line if len(line) < 300 else line[:300] + " ..."))
    return subprocess.run(cmd, check=True, **kw)


# --- sources ----------------------------------------------------------------


def universe():
    """Soong's framework-non-updatable-sources over the fetched projects:
    (java files, aidl files, filegroups not available)."""
    tree = blueprint.Tree(AOSP, "x86_64")
    for proj in (FW, NATIVE, MODULES_UTILS):
        for bp in sorted(proj.rglob("Android.bp")):
            rel = bp.relative_to(proj).as_posix()
            if "/tests/" in "/" + rel or rel.startswith("services/"):
                continue
            try:
                tree.read(bp)
            except blueprint.ParseError as e:
                log(f"warning: {bp}: {e}")
    m = tree.module("framework-non-updatable-sources")
    files, missing, generated = [], [], []
    for s in m.get("device_common_srcs", []):
        try:
            for f in tree.expand(m["__dir"], s):
                (generated if f.startswith(":") else files).append(f)
        except KeyError:
            missing.append(s)
    # The framework's static libraries that are unstable AIDL interfaces of
    # the fetched projects (dropboxmanager_aidl-java, ...): their AIDL is
    # compiled into framework.jar, as Soong links their -java libraries.
    for lib in tree.flatten("framework-minus-apex-defaults").get("static_libs", []):
        if not lib.endswith("-java") or re.search(r"-V\d+-java$", lib):
            continue
        name = lib[: -len("-java")]
        if name not in tree.by_name or tree.module(name)["__type"] != "aidl_interface":
            continue
        props = tree.flatten(name)
        if not props.get("unstable"):
            continue
        try:
            files += [f for f in tree.sources(props) if not f.startswith(":")]
        except KeyError:
            missing.append(":" + name)
    files = sorted(set(files))
    java = [Path(f) for f in files if f.endswith(".java")]
    aidl = [Path(f) for f in files if f.endswith(".aidl")]
    return java, aidl, missing, generated, tree


PACKAGE = re.compile(r"^\s*package\s+([\w.]+)\s*;", re.M)


def package_of(path):
    text = path.read_text(encoding="utf-8", errors="replace")
    m = PACKAGE.search(text)
    return m.group(1) if m else ""


def source_root(path):
    """The directory a source file's package path starts at."""
    pkg = package_of(path)
    d = path.parent
    for part in reversed(pkg.split(".") if pkg else []):
        if d.name != part:
            return None
        d = d.parent
    return d


# --- generated sources ---------------------------------------------------------


def gen_messagequeue(gen):
    """Soong's messagequeue-gen: the default (CombinedMessageQueue) variant."""
    d = gen / "messagequeue" / "android" / "os"
    d.mkdir(parents=True, exist_ok=True)
    shutil.copy2(FW / "core" / "java" / "android" / "os" / "CombinedMessageQueue" / "MessageQueue.java",
                 d / "MessageQueue.java")
    return gen / "messagequeue"


def gen_aidl(gen, aidl_files, report, include_roots=(), per_file_args=None):
    """Java for every AIDL file of the universe. Files whose imports are not
    available (types of projects that are not fetched) are reported."""
    out = gen / "aidl"
    if out.is_dir():
        shutil.rmtree(out)
    out.mkdir(parents=True)
    roots = []
    by_root = {}
    for f in aidl_files:
        r = source_root(f)
        if r is None:
            report["aidl_skipped"].append({"file": rel(f), "reason": "package does not match the path"})
            continue
        if r not in roots:
            roots.append(r)
        by_root.setdefault(r, []).append(f)
    # Extra import roots Soong passes (framework-minus-apex-defaults aidl
    # include_dirs that exist in the fetched projects).
    for extra in (FW / "media" / "aidl", FW / "telecomm" / "framework" / "aidl-export",
                  NATIVE / "libs" / "permission" / "aidl", NATIVE / "aidl" / "binder",
                  *include_roots):
        if extra.is_dir() and extra not in roots:
            roots.append(extra)
    inc = [f"-I{r}" for r in roots]
    base = [AIDL, "--lang=java", "--transaction_names", "-o", out] + inc

    ok = 0
    todo = [f for r in roots for f in by_root.get(r, [])]
    # One process per file: aidl stops at the first file that fails.
    for i, f in enumerate(todo):
        extra = (per_file_args or {}).get(f, [])
        r = subprocess.run([str(a) for a in base] + extra + [str(f)], capture_output=True, text=True)
        if r.returncode == 0:
            ok += 1
        else:
            msg = (r.stderr or r.stdout).strip().splitlines()
            reason = msg[0].replace("ERROR: ", "").replace(str(f), "").lstrip(": ") if msg else "failed"
            report["aidl_skipped"].append({"file": rel(f), "reason": reason[:300]})
    log(f"aidl: {ok} of {len(todo)} files, {len(todo) - ok} skipped")
    fix_aidl_output(out)
    return out


def fix_aidl_output(out):
    """aidl writes an empty file for each unstructured parcelable
    declaration (the class is hand-written Java); those are removed. Source
    positions in annotations use the path as given, which on Windows has
    backslashes: they become forward slashes so the Java string is valid."""
    for f in out.rglob("*.java"):
        if f.stat().st_size == 0:
            f.unlink()
            continue
        text = f.read_text(encoding="utf-8")
        prefix = str(AOSP) + "\\"
        new = re.sub(r'overrideSourcePosition="([^"]*)"',
                     lambda m: 'overrideSourcePosition="%s"'
                     % m.group(1).replace(prefix, "").replace("\\", "/"),
                     text)
        if new != text:
            f.write_text(new, encoding="utf-8", newline="\n")


PERFETTO = AOSP / "external" / "perfetto"
# Projects whose aconfig declarations become flag classes in framework.jar.
# libcore's and ART's flags are in the boot class path jars already.
ACONFIG_PROJECTS = [FW, NATIVE, AOSP / "system" / "server_configurable_flags"]
PROTOBUF_SRC = AOSP / "external" / "protobuf" / "src"


def filegroup_files(tree, bp, name, report):
    try:
        tree.read(bp)
        m = tree.module(name)
        return [Path(f) for f in tree.sources(tree.select_blocks(m, None)) if not f.startswith(":")]
    except (KeyError, FileNotFoundError, blueprint.ParseError) as e:
        report.setdefault("protos_not_available", []).append(f"{name}: {e}")
        return []


def gen_javastream(gen, tree, report):
    """framework-javastream-protos (ProtoLibraries.bp) and
    perfetto_trace_javastream_protos_jarjar (frameworks/base/Android.bp):
    protoc-gen-javastream's output, from gen_javastream.py."""
    out = gen / "javastream"
    if out.is_dir():
        shutil.rmtree(out)
    out.mkdir(parents=True)
    srcs = sorted((FW / "core" / "proto").rglob("*.proto")) + sorted((FW / "libs" / "incident").rglob("*.proto"))
    srcs += filegroup_files(tree, FW / "proto" / "Android.bp", "ipconnectivity-proto-src", report)
    stats = AOSP / "frameworks" / "proto_logging" / "stats" / "Android.bp"
    srcs += filegroup_files(tree, stats, "libstats_atom_enum_protos", report)
    srcs += filegroup_files(tree, stats, "libstats_atom_message_protos", report)
    srcs += filegroup_files(tree, AOSP / "system" / "core" / "debuggerd" / "proto" / "Android.bp",
                            "libtombstone_proto-src", report)
    report.setdefault("protos_not_available", []).append(
        "aconfigd_protos: not defined in the fetched system/server_configurable_flags")
    argfile = gen / "javastream.args"
    argfile.write_text("\n".join(str(s) for s in srcs), encoding="utf-8")
    run([sys.executable, "-I", HERE / "gen_javastream.py", "-I", AOSP, "-I", PROTOBUF_SRC,
         out, f"@{argfile}"])
    # Perfetto: only the messages the framework uses (include_filter of the
    # genrule), renamed as framework-jarjar-rules.txt renames them.
    bp = PERFETTO / "Android.bp"
    psrcs = filegroup_files(tree, bp, "perfetto_javastream_filegroup_proto", report)
    text = bp.read_text(encoding="utf-8")
    i = text.index('name: "perfetto_trace_javastream_protos"')
    j = text.index("--javastream_out", i)
    flt = "".join(re.findall(r'"([^"]*)"', text[i:j]))
    flt = flt.split("include_filter:", 1)[1].split()[0]
    (gen / "perfetto.args").write_text("\n".join(str(s) for s in psrcs), encoding="utf-8")
    run([sys.executable, "-I", HERE / "gen_javastream.py", "-I", PERFETTO, "-I", PROTOBUF_SRC,
         "-I", AOSP, "--filter", flt, "--rename", "perfetto.protos=android.internal.perfetto.protos",
         out, f"@{gen / 'perfetto.args'}"])
    return out


def gen_statslog(gen, tree, generated, report, sources=()):
    """The statslog-*-java-gen genrules of the source universe
    (FrameworkStatsLog, TelephonyStatsLog, ...): stats-log-api-gen's Java
    output, from gen_statslog.py with the genrule's arguments."""
    out = gen / "statslog"
    if out.is_dir():
        shutil.rmtree(out)
    out.mkdir(parents=True)
    done = []
    # modules-utils-expresslog, a static library of the framework (its
    # sources come in through the source path), logs with StatsExpressLog.
    extra = [s for s in tree.module("modules-utils-expresslog").get("srcs", [])
             if s.startswith(":")]
    for g in list(generated) + [x for x in extra if x not in generated]:
        name = g[1:]
        if not name.startswith("statslog-"):
            continue
        m = tree.module(name)
        cmd = m.get("cmd", "")
        args = cmd.split()
        def val(flag):
            return args[args.index(flag) + 1] if flag in args else None
        module, pkg, cls = val("--module"), val("--javaPackage"), val("--javaClass")
        if not (module and pkg and cls):
            report.setdefault("statslog_skipped", []).append(name)
            continue
        dest = out / Path(*pkg.split(".")) / f"{cls}.java"
        extra = ["--worksource"] if "--worksource" in args else []
        run([sys.executable, "-I", HERE / "gen_statslog.py", dest, AOSP, "--module", module,
             "--javaPackage", pkg, "--javaClass", cls] + extra)
        done.append(cls)
    # Statslog genrules of other projects' static libraries, named in
    # sources.toml (`statslog`: {module, package, class}).
    for e in sources:
        for x in e.get("statslog", []):
            dest = out / Path(*x["package"].split(".")) / f"{x['class']}.java"
            run([sys.executable, "-I", HERE / "gen_statslog.py", dest, AOSP, "--module",
                 x["module"], "--javaPackage", x["package"], "--javaClass", x["class"]])
            done.append(x["class"])
    report["statslog"] = done
    return out


def gen_aconfig(gen):
    out = gen / "aconfig"
    if out.is_dir():
        shutil.rmtree(out)
    decls = []
    for proj in ACONFIG_PROJECTS:
        decls += [d for d in sorted(proj.rglob("*.aconfig")) if "/tests/" not in d.as_posix()]
    listing = gen / "aconfig-files.txt"
    listing.write_text("".join(f"{d}\n" for d in decls), encoding="utf-8")
    run([sys.executable, "-I", HERE / "gen_aconfig.py", out, f"@{listing}"],
        stdout=subprocess.DEVNULL)
    return out


FLAG_USE = re.compile(r"\b((?:[a-z_][\w]*\.)+)Flags\.(\w+)")
FLAG_IMPORT = re.compile(r"^\s*import\s+(static\s+)?((?:[a-z_][\w]*\.)+)Flags(?:\.(\w+))?\s*;", re.M)
SIMPLE_USE = re.compile(r"(?<![\w.])Flags\.(\w+)")


def snake(name):
    if name.startswith("FLAG_"):
        return name[5:].lower()
    return re.sub(r"(?<=[a-z0-9])([A-Z])", r"_\1", name).lower()


def gen_aconfig_from_uses(gen, java_files, report):
    """Flag classes of aconfig packages declared in projects that are not
    fetched (frameworks/av, packages/modules/*, ...), with the flags the
    framework's sources name, all disabled like every other flag here. The
    declarations are not available, so the flag set is what the sources use;
    the values are the same as a declaration would give at its default."""
    sys.path.insert(0, str(HERE))
    import gen_aconfig as ga
    out = gen / "aconfig-uses"
    if out.is_dir():
        shutil.rmtree(out)
    known = set()
    for f in (gen / "aconfig").rglob("Flags.java"):
        known.add(f.parent.relative_to(gen / "aconfig").as_posix().replace("/", "."))
    have_source = set()
    for f in java_files:
        if f.name == "Flags.java":
            have_source.add(package_of(f))
    uses = {}
    for f in java_files:
        text = f.read_text(encoding="utf-8", errors="replace")
        if "Flags" not in text:
            continue
        imported = None
        for m in FLAG_IMPORT.finditer(text):
            pkg = m.group(2)[:-1]
            uses.setdefault(pkg, set())
            if m.group(1) and m.group(3):
                uses[pkg].add(m.group(3))
            elif not m.group(1):
                imported = pkg
        for m in FLAG_USE.finditer(text):
            uses.setdefault(m.group(1)[:-1], set()).add(m.group(2))
        if imported is None and package_of(f) not in known | have_source:
            # Flags of the file's own package (no import needed).
            if SIMPLE_USE.search(text) and not (f.parent / "Flags.java").exists():
                imported = package_of(f)
        if imported:
            for m in SIMPLE_USE.finditer(text):
                uses.setdefault(imported, set()).add(m.group(1))
    made = {}
    boot = boot_module()
    for pkg, names in sorted(uses.items()):
        if pkg in known or pkg in have_source or not pkg:
            continue
        if (boot / Path(*pkg.split("."))).is_dir():
            continue  # flags of the boot class path (libcore, ART)
        by_method = {}
        for n in sorted(names, key=lambda x: not x.startswith("FLAG_")):
            if n in ("FEATURE_FLAGS", "class") or n[0].isupper() and not n.startswith("FLAG_"):
                continue
            s = snake(n)
            by_method.setdefault(ga.camel(s), s)
        flags = set(by_method.values())
        if not flags:
            continue
        ga.emit(str(out), pkg, sorted(flags))
        made[pkg] = len(flags)
    report["aconfig_from_uses"] = made
    log(f"aconfig from uses: {len(made)} packages of unfetched projects")
    return out


def gen_logtags(gen):
    out = gen / "logtags"
    if out.is_dir():
        shutil.rmtree(out)
    tags = sorted((FW / "core" / "java").rglob("*.logtags"))
    run([sys.executable, "-I", HERE / "gen_logtags.py", out] + tags)
    return out


def gen_expresslog(gen):
    """expresslog-catalog-gen (a static library of the framework through
    modules-utils-expresslog): com.android.modules.expresslog.MetricIds from
    the express metric catalog."""
    out = gen / "expresslog"
    if out.is_dir():
        shutil.rmtree(out)
    catalog = AOSP / "frameworks" / "proto_logging" / "stats" / "express" / "catalog"
    run([sys.executable, "-I", HERE / "gen_expresslog.py", out, catalog])
    return out


def gen_systemfeatures(gen, java_files):
    """Soong's java_system_features_srcs (systemfeatures-gen-srcs):
    com.android.internal.pm.RoSystemFeatures without build-time features, as
    SystemFeaturesGenerator writes it for a product that declares none:
    every query goes to the package manager at run time."""
    out = gen / "systemfeatures"
    if out.is_dir():
        shutil.rmtree(out)
    d = out / "com" / "android" / "internal" / "pm"
    d.mkdir(parents=True)
    used = set()
    use = re.compile(r"RoSystemFeatures\.hasFeature(\w+)\(")
    for f in java_files:
        text = Path(f).read_text(encoding="utf-8", errors="replace")
        if "RoSystemFeatures" in text:
            used.update(use.findall(text))
    lines = [
        "// Generated by aosp/framework/build.py (gen_systemfeatures); do not edit.",
        "package com.android.internal.pm;",
        "",
        "import android.content.Context;",
        "import android.content.pm.FeatureInfo;",
        "import android.content.pm.PackageManager;",
        "import android.util.ArrayMap;",
        "",
        "/** System features known at build time: none. @hide */",
        "public final class RoSystemFeatures {",
    ]
    for name in sorted(used):
        const = "FEATURE_" + re.sub(r"(?<!^)(?=[A-Z])", "_", name).upper()
        lines += [
            f"    public static boolean hasFeature{name}(Context context) {{",
            f"        return hasFeatureFallback(context, PackageManager.{const});",
            "    }",
        ]
    lines += [
        "    private static boolean hasFeatureFallback(Context context, String featureName) {",
        "        return context.getPackageManager().hasSystemFeature(featureName);",
        "    }",
        "    public static Boolean maybeHasFeature(String featureName, int version) {",
        "        return null;",
        "    }",
        "    public static ArrayMap<String, FeatureInfo> getReadOnlySystemEnabledFeatures() {",
        "        return new ArrayMap<>(0);",
        "    }",
        "}",
    ]
    (d / "RoSystemFeatures.java").write_text("\n".join(lines) + "\n", encoding="utf-8")
    # SystemFeaturesMetadataProcessor's output (an annotation processor of
    # the framework build): the FEATURE constants of PackageManager,
    # de-duplicated by value and sorted by name. Without it the repair step
    # would leave PackageManager.SDK_FEATURE_COUNT at 0.
    pm = (FW / "core" / "java" / "android" / "content" / "pm" / "PackageManager.java").read_text(
        encoding="utf-8", errors="replace")
    feature = re.compile(r"@SdkConstant\(SdkConstantType\.FEATURE\)\s*"
                         r"(?:@\w+(?:\([^)]*\))?\s*)*"
                         r"public\s+static\s+final\s+String\s+(\w+)\s*=\s*\"([^\"]+)\"\s*;")
    by_value = {}
    for name, value in feature.findall(pm):
        by_value[value] = name
    names = sorted(by_value.values())
    meta = [
        "// Generated by aosp/framework/build.py (gen_systemfeatures); do not edit.",
        "package com.android.internal.pm;",
        "",
        "import android.content.pm.PackageManager;",
        "import android.util.ArraySet;",
        "",
        "import java.util.Collections;",
        "",
        "/** @hide */",
        "public final class SystemFeaturesMetadata {",
        f"    public static final int SDK_FEATURE_COUNT = {len(names)};",
        f"    private static final ArraySet<String> sFeatures = new ArraySet<>({len(names)});",
        "    static {",
        "        final String[] features = {",
    ] + [f"            PackageManager.{n}," for n in names] + [
        "        };",
        "        Collections.addAll(sFeatures, features);",
        "    }",
        "    public static int maybeGetSdkFeatureIndex(String featureName) {",
        "        return sFeatures.indexOf(featureName);",
        "    }",
        "}",
    ]
    (d / "SystemFeaturesMetadata.java").write_text("\n".join(meta) + "\n", encoding="utf-8")
    log(f"system features metadata: {len(names)} SDK features")
    return out


CACHED_DEFAULTS = re.compile(r"@CachedPropertyDefaults\s*(\(([^)]*)\))?\s*"
                             r"(?:@[\w.]+(?:\([^)]*\))?\s*)*"
                             r"(?:public\s+|final\s+|abstract\s+)*class\s+(\w+)")
CACHED_METHOD = re.compile(r"@CachedProperty\s*(\(([^)]*)\))?\s*"
                           r"((?:@[\w.]+(?:\([^)]*\))?\s*|public\s+|private\s+|protected\s+|"
                           r"static\s+|final\s+|synchronized\s+)*)"
                           r"([\w.<>\[\], ?]+?)\s+(\w+)\s*\(([^)]*)\)")


def annotation_args(text):
    """{name: raw value} of an annotation's arguments (no nested parentheses)."""
    args = {}
    for m in re.finditer(r"(\w+)\s*=\s*(\"[^\"]*\"|\{[^}]*\}|[^,]+)", text or ""):
        args[m.group(1)] = m.group(2).strip()
    return args


def strip_type_annotations(t):
    return re.sub(r"@[\w.]+(?:\([^)]*\))?\s*", "", t).strip()


def gen_cachedproperty(gen, java_files):
    """CachedPropertyProcessor's output (an annotation processor of the
    framework build, tools/processors/property_cache): for each class
    annotated @CachedPropertyDefaults, <Class>Cache with one IpcDataCache
    per @CachedProperty method, its getters and its invalidation. Without it
    the repair step leaves UserManager without its constructor."""
    out = gen / "cachedproperty"
    if out.is_dir():
        shutil.rmtree(out)
    out.mkdir(parents=True)
    prim = {"int": "Integer", "boolean": "Boolean", "long": "Long", "float": "Float",
            "double": "Double", "byte": "Byte", "short": "Short", "char": "Character"}
    made = []
    for f in java_files:
        text = Path(f).read_text(encoding="utf-8", errors="replace")
        if "@CachedPropertyDefaults" not in text:
            continue
        cm = CACHED_DEFAULTS.search(text)
        if not cm:
            continue
        pkg = package_of(Path(f))
        cls = cm.group(3)
        defaults = annotation_args(cm.group(2))
        class_module = defaults.get("module", '"system_server"').strip('"')
        class_max = int(defaults.get("max", "32"))
        gen_name = defaults.get("name", '""').strip('"') or cls + "Cache"
        imports = {m.group(1).rsplit(".", 1)[1]: m.group(1)
                   for m in re.finditer(r"^\s*import\s+([\w.]+)\s*;", text, re.M)}
        nested = set(re.findall(r"\b(?:class|interface|record|enum)\s+(\w+)", text)) - {cls}

        def qualify(t):
            def one(m):
                n = m.group(0)
                if n in nested:
                    return f"{pkg}.{cls}.{n}"
                return imports.get(n, n)
            return re.sub(r"(?<![\w.])[A-Z]\w*", one, t)

        def boxed(t):
            return "java.lang." + prim[t] if t in prim else qualify(t)

        body, inits = [], []
        for m in CACHED_METHOD.finditer(text):
            a = annotation_args(m.group(2))
            mods = a.get("mods", "{CacheModifier.STATIC}")
            static = "STATIC" in mods
            st = "static " if static else ""
            ret = boxed(strip_type_annotations(m.group(4)))
            name = m.group(5)
            params = [p for p in re.split(r",(?![^<]*>)", m.group(6)) if p.strip()]
            if name.startswith("get"):
                prop = name[3:]
            elif name.startswith("is"):
                prop = name[2:]
            else:
                prop = name[0].upper() + name[1:]
            api = a.get("api", '""').strip('"') or re.sub(
                r"(?<!^)(?=[A-Z])", "_", cls + prop).lower()
            module = a.get("module", '""').strip('"') or class_module
            size = int(a.get("max", "-1"))
            size = class_max if size == -1 else size
            nulls = a.get("cacheNulls", "false")
            var = ("s" if static else "m") + prop
            lock = var + "Lock"
            if params:
                ptype = strip_type_annotations(params[0])
                ptype = ptype.rsplit(None, 1)[0]
                inp = boxed(ptype.removeprefix("final ").strip())
            else:
                inp = "java.lang.Void"
            cache = f"IpcDataCache<{inp}, {ret}>"
            body += [
                f"    private {st}final Object {lock} = new Object();",
                f"    private {st}{cache} {var};",
            ]
            variants = [True, False] if params else [False]
            for bypass in variants:
                sig = [f"IpcDataCache.RemoteCall<{inp}, {ret}> binderCall"]
                if bypass:
                    sig.append(f"IpcDataCache.BypassCall<{inp}> bypassPredicate")
                if params:
                    sig.append(f"{inp} query")
                q = "query(query)" if params else "query(null)"
                body += [
                    f"    public {st}{ret} {name}({', '.join(sig)}) {{",
                    f"        if ({var} != null) {{",
                    f"            return {var}.{q};",
                    "        }",
                    f"        synchronized ({lock}) {{",
                    f"            if ({var} == null) {{",
                    f"                IpcDataCache.Config config = new IpcDataCache.Config({size}, "
                    f"\"{module}\", \"{api}\", \"{prop}\");",
                    f"                config = config.cacheNulls({nulls});",
                    f"                {var} = new IpcDataCache(config, binderCall"
                    + (", bypassPredicate" if bypass else "") + ");",
                    "            }",
                    "        }",
                    f"        return {var}.{q};",
                    "    }",
                ]
            body += [
                f"    public static final void invalidate{prop}() {{",
                f"        IpcDataCache.invalidateCache(\"{module}\", \"{api}\");",
                "    }",
            ]
            inits.append(f"        {gen_name}.invalidate{prop}();")
        if not inits:
            continue
        lines = [
            "// Generated by aosp/framework/build.py (gen_cachedproperty); do not edit.",
            f"package {pkg};",
            "",
            "import android.os.IpcDataCache;",
            "",
            "/** @hide */",
            f"public class {gen_name} {{",
        ] + body + [
            "    public static void initCache() {",
        ] + inits + [
            "    }",
            "}",
        ]
        d = out / pkg.replace(".", "/")
        d.mkdir(parents=True, exist_ok=True)
        (d / f"{gen_name}.java").write_text("\n".join(lines) + "\n", encoding="utf-8")
        made.append(f"{pkg}.{gen_name} ({len(inits)})")
    log(f"cached properties: {', '.join(made) or 'none'}")
    return out


def rel(p):
    try:
        return Path(p).relative_to(AOSP).as_posix()
    except ValueError:
        return str(p)


# --- framework-res --------------------------------------------------------------


def aconfig_flag_values():
    """name=false for every flag declared in frameworks/base (aapt2
    --feature-flags): the same defaults as the Java flag classes."""
    import importlib.util
    spec = importlib.util.spec_from_file_location("gen_aconfig", HERE / "gen_aconfig.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    vals = []
    for d in [d for proj in ACONFIG_PROJECTS for d in sorted(proj.rglob("*.aconfig"))]:
        if "/tests/" in d.as_posix():
            continue
        package, flags = mod.parse(d)
        for f in flags or []:
            vals.append(f"{package}.{f['name']}=false")
    # Flags declared in projects that are not fetched (frameworks/av,
    # packages/modules/*, ...) but named by framework-res: also disabled.
    named = set()
    res = FW / "core" / "res"
    for p in [res / "AndroidManifest.xml"] + sorted((res / "res").rglob("*.xml")):
        for m in re.finditer(r'featureFlag=\s*"!?([\w.]+)"', p.read_text(encoding="utf-8", errors="replace")):
            named.add(m.group(1))
    declared = {v.split("=")[0] for v in vals}
    vals += [f"{n}=false" for n in named - declared]
    return sorted(set(vals))


def build_res(gen):
    """framework-res.apk and its R.java / Manifest.java (core/res/Android.bp)."""
    res = FW / "core" / "res"
    work = OUT / "res"
    work.mkdir(parents=True, exist_ok=True)
    # remote-color-resources-arsc: a small resource table packaged as a raw
    # resource of framework-res.
    rc = work / "remote-color"
    rc.mkdir(exist_ok=True)
    rcres = res / "remote_color_resources_res" / "values"
    run([AAPT2, "compile", rcres / "public.xml", "-o", rc])
    run([AAPT2, "compile", rcres / "colors.xml", "-o", rc])
    run([AAPT2, "link", "-o", rc / "remote-color-resources.apk", "--manifest",
         res / "RemoteThemeColorsAndroidManifest.xml",
         rc / "values_public.arsc.flat", rc / "values_colors.arsc.flat"])
    extra = work / "extra-res"
    (extra / "raw").mkdir(parents=True, exist_ok=True)
    (extra / "values").mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(rc / "remote-color-resources.apk") as z:
        (extra / "raw" / "remote_views_color_resources.arsc").write_bytes(z.read("resources.arsc"))
    shutil.copy2(res / "remote_color_resources_res" / "symbols.xml", extra / "values" / "symbols.xml")

    # Resources can be gated on aconfig flags (android:featureFlag); aapt2
    # needs the value of every flag they name.
    flags = work / "feature-flags.txt"
    flags.write_text(",".join(aconfig_flag_values()), encoding="utf-8")
    compiled = work / "compiled.zip"
    if compiled.exists():
        compiled.unlink()
    run([AAPT2, "compile", "--dir", res / "res", "-o", compiled, "--feature-flags", f"@{flags}"])
    extra_zip = work / "extra.zip"
    if extra_zip.exists():
        extra_zip.unlink()
    run([AAPT2, "compile", "--dir", extra, "-o", extra_zip])

    java = gen / "R"
    if java.is_dir():
        shutil.rmtree(java)
    java.mkdir(parents=True)
    apk = OUT / "framework-res.apk"
    run([AAPT2, "link", "-o", apk,
         "--manifest", res / "AndroidManifest.xml",
         "--java", java,
         "--private-symbols", "com.android.internal",
         "--no-auto-version", "--auto-add-overlay", "--enable-sparse-encoding",
         # Soong's defaults for platform apps.
         "--min-sdk-version", "37", "--target-sdk-version", "37",
         "--version-code", "37", "--version-name", "17",
         "-A", res / "assets",
         "--feature-flags", f"@{flags}",
         "-x",  # the framework's package id (0x01)
         compiled, extra_zip])
    return java, apk


# --- javac / d8 -------------------------------------------------------------------


def write_argfile(path, args):
    with open(path, "w", encoding="utf-8", newline="\n") as f:
        for a in args:
            f.write('"' + str(a).replace("\\", "/") + '"\n')


def boot_module():
    """java.base as javac sees it: the classes of core-oj, core-libart and
    core-icu4j and libcore's module-info, without the compile-only
    annotation stubs build_boot.py compiled into the same directory (the
    framework has the real android.annotation package, from modules-utils)."""
    d = OUT / "boot-module"
    stamp = d / ".complete"
    if stamp.is_file():
        return d
    if d.is_dir():
        shutil.rmtree(d)
    d.mkdir(parents=True)
    for lib in ("core-oj", "core-libart", "core-icu4j"):
        with zipfile.ZipFile(S1 / "java" / "classes" / f"{lib}-classes.jar") as z:
            z.extractall(d)
    shutil.copy2(BOOT_CLASSES / "module-info.class", d / "module-info.class")
    stamp.write_text("", encoding="utf-8")
    return d


def boot_exports():
    """--add-exports for every package of the boot class path: the framework
    is part of the platform and uses java.base's internal packages (libcore,
    dalvik, android.system, ...), as Soong's core_platform system modules
    allow."""
    pkgs = set()
    mod = boot_module()
    for p in mod.rglob("*.class"):
        pkg = p.parent.relative_to(mod).as_posix().replace("/", ".")
        if pkg and pkg != ".":
            pkgs.add(pkg)
    out = []
    for pkg in sorted(pkgs):
        out += ["--add-exports", f"java.base/{pkg}=ALL-UNNAMED"]
    return out




# --- sources of other projects (sources.toml) -------------------------------------

GITILES = "https://android.googlesource.com/platform"
DEPS = OUT / "deps"


def load_sources():
    import tomllib
    with open(HERE / "sources.toml", "rb") as f:
        return tomllib.load(f)["source"]


def fetch_url(url, attempts=6):
    """The body of url; gitiles answers 429 or 503 when it throttles, so
    those (and connection errors) are retried with a growing delay."""
    import time
    import urllib.error
    import urllib.request
    for i in range(attempts):
        try:
            return urllib.request.urlopen(url, timeout=300).read()
        except urllib.error.HTTPError as err:
            if err.code not in (429, 500, 502, 503, 504) or i == attempts - 1:
                raise
        except (urllib.error.URLError, TimeoutError, ConnectionError):
            if i == attempts - 1:
                raise
        delay = 10 * 2 ** i
        log(f"retrying in {delay} s")
        time.sleep(delay)


def fetch_sources(entries):
    """Each entry's directories, from gitiles archives at the pinned commit,
    into out/framework/deps/<project>/<dir>. A directory is fetched again when
    its commit changes."""
    import io
    import tarfile
    import urllib.request
    for e in entries:
        if e.get("local"):
            continue  # a project of aosp.lock, fetched by cargo xtask fetch
        dirs = (e.get("java", []) + e.get("aidl", []) + e.get("aidl_include", [])
                + [r["dir"] for r in e.get("resources", [])]
                + e.get("native", [])
                + e.get("aconfig", []) + e.get("implicit", []) + e.get("sysprop", [])
                + e.get("nano", []) + e.get("java_base", []) + e.get("hidl_include", [])
                + [x["dir"] for x in e.get("hidl", [])]
                + ([e["annotation_processor"]["dir"]] if e.get("annotation_processor") else [])
                + [x["dir"] for x in e.get("xsd", [])]
                + [v["dir"] for v in e.get("aidl_versioned", [])]
                + [x["dir"] for x in e.get("aidl_files", [])]
                + [x["dir"] for x in e.get("java_files", [])]
                + ([e["device_protos"]["dir"]] if e.get("device_protos") else []))
        # The stamp names the commit and, for an entry with `rewrite` or
        # `skip`, a digest of them: a directory written under other
        # rewrites (one since removed, for example) is fetched again.
        key = e["commit"]
        if e.get("rewrite") or e.get("skip"):
            import hashlib
            import json
            spec = json.dumps([e.get("rewrite", []), e.get("skip", [])], sort_keys=True)
            key += " " + hashlib.sha256(spec.encode("utf-8")).hexdigest()[:16]
        for d in sorted(set(dirs)):
            dest = DEPS / e["project"] / d
            stamp = dest / ".commit"
            if stamp.is_file() and stamp.read_text().strip() == key:
                continue
            path = f"/{d}" if d else ""
            url = f"{GITILES}/{e['project']}/+archive/{e['commit']}{path}.tar.gz"
            log(f"fetching {url}")
            data = fetch_url(url)
            if dest.is_dir():
                shutil.rmtree(dest)
            dest.mkdir(parents=True)
            # `skip`: directories of the project that are never written
            # (test data such as PDF test files).
            skip = [s.strip("/") + "/" for s in e.get("skip", [])]
            with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as tf:
                for m in tf.getmembers():
                    rel = f"{d}/{m.name}" if d else m.name
                    if any((rel.rstrip("/") + "/").startswith(s) for s in skip):
                        continue
                    target = (dest / m.name).resolve()
                    if not str(target).startswith(str(dest.resolve())):
                        raise SystemExit(f"{url}: unsafe path {m.name}")
                    if m.issym() or m.islnk() or m.isdev():
                        continue  # links are not needed by this build
                    if m.isdir():
                        target.mkdir(parents=True, exist_ok=True)
                    elif m.isfile():
                        target.parent.mkdir(parents=True, exist_ok=True)
                        target.write_bytes(tf.extractfile(m).read())
            stamp.write_text(key, encoding="utf-8")
        apply_rewrites(e)


def apply_rewrites(e):
    """An entry's `rewrite` list on its fetched files: each `old` text is
    replaced by `new` (projects outside aosp.lock have no patches/). A file
    already rewritten is left as it is; an `old` that is not found fails the
    build, since the upstream file changed."""
    for r in e.get("rewrite", []):
        path = DEPS / e["project"] / r["file"]
        text = path.read_text(encoding="utf-8")
        if r["old"] in text:
            path.write_text(text.replace(r["old"], r["new"], 1), encoding="utf-8", newline="\n")
        elif r["new"] not in text:
            raise SystemExit(f"rewrite of {path}: the text to replace is not there")


def renamed_root(e, root):
    """A copy of a Java source root with package prefixes renamed (`rename`,
    one rule or a list), the source-level equivalent of the jarjar rules
    Soong applies to the library (every occurrence of the package name, and
    the directory layout)."""
    rules = e["rename"] if isinstance(e["rename"], list) else [e["rename"]]
    out = OUT / "renamed" / e["project"] / root.relative_to(dep_dir(e, ""))
    stamp = out / ".done"
    key = " ".join([e.get("commit", "")] + [f"{r['from']}={r['to']}" for r in rules]).strip()
    if stamp.is_file() and stamp.read_text() == key:
        return out
    if out.is_dir():
        shutil.rmtree(out)
    rules = [(re.compile(r"(?<![\w.])" + re.escape(r["from"]) + r"\b"), r["to"],
              r["from"].replace(".", "/") + "/", r["to"].replace(".", "/") + "/") for r in rules]
    for f in root.rglob("*.java"):
        r = f.relative_to(root).as_posix()
        text = f.read_text(encoding="utf-8")
        for pat, to, frm_dir, to_dir in rules:
            text = pat.sub(to, text)
        for _, _, frm_dir, to_dir in rules:
            if r.startswith(frm_dir):
                r = to_dir + r[len(frm_dir):]
                break
        dest = out / r
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_text(text, encoding="utf-8", newline="\n")
    stamp.write_text(key, encoding="utf-8")
    return out


def java_base_classes(sources):
    """Classes of java.base's packages that build_boot.py leaves out of the
    core libraries since they wrap OkHttp, which is built after them
    (libcore.net.http.HttpURLConnectionFactory, which Network.openConnection
    uses): compiled into java.base, against okhttp.jar, and added to
    boot_module() for javac. They are packaged in framework.jar: the boot
    class path is one class loader. Returns [(entry, bytes)]."""
    files = [f for e in sources for d in e.get("java_base", [])
             for f in sorted(dep_dir(e, d).rglob("*.java"))]
    mod = boot_module()
    have = {n for j in BOOT_JARS for n in api_class_names(j)}
    files = [f for f in files if source_key(f)[:-len(".java")] not in have]
    if not files:
        return []
    out = OUT / "java-base"
    if out.is_dir():
        shutil.rmtree(out)
    out.mkdir(parents=True)
    # The patched module's sources: only the files that are not built.
    src = OUT / "java-base-src"
    if src.is_dir():
        shutil.rmtree(src)
    copies = []
    for f in files:
        dest = src / source_key(f)
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(f, dest)
        copies.append(dest)
    args = ["-encoding", "UTF-8", "-source", JAVA_VERSION, "-target", JAVA_VERSION,
            "--system=none", "--module-path", mod, "--add-modules", "java.base",
            "--patch-module", f"java.base={src}", "--add-reads", "java.base=ALL-UNNAMED",
            "-XDstringConcat=inline", "-g", "-nowarn", "-Xlint:none", "-proc:none",
            "-classpath", os.pathsep.join(
                [str(j) for j in PROVIDER_CLASSES] + [str(BOOT_CLASSES)]),
            "-d", out] + copies
    write_argfile(OUT / "java-base.args", args)
    run(["javac", f"@{OUT / 'java-base.args'}"])
    entries = []
    for c in sorted(out.rglob("*.class")):
        name = c.relative_to(out).as_posix()
        dest = mod / name
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(c, dest)
        entries.append((name, c.read_bytes()))
    log(f"java.base: {len(entries)} classes added to framework.jar")
    return entries


def api_class_names(jar):
    """The binary names of the classes of a jar."""
    import api_check
    return api_check.jar_classes(jar)


def gen_nano(gen, sources):
    """Soong's `proto: { type: "nano" }` static libraries of the framework
    (framework-protos, devicepolicyprotosnano, libaconfig_java_proto_nano),
    with the nano runtime renamed as their jarjar rules rename it."""
    out = gen / "nano"
    if out.is_dir():
        shutil.rmtree(out)
    files, roots = [], [AOSP, PROTOBUF_SRC]
    for e in sources:
        for d in e.get("nano", []):
            p = dep_dir(e, d)
            files += sorted(p.rglob("*.proto")) if p.is_dir() else [p]
            if not e.get("local"):
                roots.append(dep_dir(e, ""))
    args = [sys.executable, "-I", HERE / "gen_nano.py"]
    for r in roots:
        args += ["-I", r]
    run(args + ["--runtime", "com.android.framework.protobuf.nano", out] + files)
    return out


def gen_device_protos(gen, sources):
    """aconfig_device_paths_java (a static library of the framework):
    DeviceProtos.java from its template, the line naming TEMPLATE replaced
    by the partition paths file, as the genrule's sed does."""
    out = gen / "device_protos"
    if out.is_dir():
        shutil.rmtree(out)
    out.mkdir(parents=True)
    for e in sources:
        x = e.get("device_protos")
        if not x:
            continue
        root = dep_dir(e, x["dir"])
        paths = (root / x["paths"]).read_text(encoding="utf-8")
        lines = []
        for line in (root / x["template"]).read_text(encoding="utf-8").splitlines(keepends=True):
            if "TEMPLATE" in line:
                lines.append(paths if paths.endswith("\n") else paths + "\n")
            else:
                lines.append(line)
        dest = out / "android" / "aconfig" / "DeviceProtos.java"
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_text("".join(lines), encoding="utf-8", newline="\n")
    return out


def gen_xsd(gen, sources):
    """xsd_config modules of the source universe (apex-info-list):
    gen_xsd.py."""
    out = gen / "xsd"
    if out.is_dir():
        shutil.rmtree(out)
    out.mkdir(parents=True)
    for e in sources:
        for x in e.get("xsd", []):
            run([sys.executable, "-I", HERE / "gen_xsd.py"]
                + (["--enums"] if x.get("enums_only") else [])
                + [out, x["package"], dep_dir(e, x["dir"]) / x["file"]])
    return out


def gen_hidl(gen, sources):
    """Java declarations of the HIDL packages the framework names
    (gen_hidl.py)."""
    out = gen / "hidl"
    if out.is_dir():
        shutil.rmtree(out)
    out.mkdir(parents=True)
    for e in sources:
        if not e.get("hidl"):
            continue
        run([sys.executable, "-I", HERE / "gen_hidl.py", "-I", dep_dir(e, ""), out]
            + [f"{dep_dir(e, x['dir']) / x.get('file', '')}={x['emit']}" for x in e["hidl"]])
    return out


def gen_annotation_processors(gen, sources, sourcepath):
    """The sources that a module's annotation processor writes (AppSearch's
    SafeParcelProcessor: the *Creator classes), from the processor itself:
    compiled with the JDK, with the classes of processor/ in place of the
    build-time libraries it uses, then run by javac over the module's
    sources. The types it looks up come in through the source path."""
    out = gen / "processed"
    if out.is_dir():
        shutil.rmtree(out)
    out.mkdir(parents=True)
    for e in sources:
        x = e.get("annotation_processor")
        if not x:
            continue
        root = dep_dir(e, x["dir"])
        tool = OUT / "processor" / e["project"]
        if tool.is_dir():
            shutil.rmtree(tool)
        tool.mkdir(parents=True)
        run(["javac", "-nowarn", "-proc:none", "-encoding", "UTF-8", "-d", tool, "-sourcepath",
             os.pathsep.join(str(p) for p in (root / "src", HERE / "processor", HERE / "stubs"))]
            + sorted((root / "src").rglob("*.java")))
        shutil.copytree(root / "resources", tool, dirs_exist_ok=True)
        files = sorted({f for d in x["sources"] for f in dep_dir(e, d).rglob("*.java")})
        # The module's own package roots come first on the source path.
        path = [dep_dir(e, d) for d in x["sources"]] + sourcepath
        args = ["-encoding", "UTF-8", "-source", JAVA_VERSION, "-target", JAVA_VERSION,
                "--system=none", "--module-path", boot_module(), "--add-modules", "java.base",
                "--add-reads", "java.base=ALL-UNNAMED"]
        args += boot_exports() + [
            "-nowarn", "-Xlint:none", "-Xmaxerrs", "100000", "-proc:only",
            # The processor runs in spite of errors in what the sources name.
            "-XDshould-stop.ifError=FLOW",
            "-processorpath", tool, "-processor", x["class"], "-s", out,
            "-sourcepath", os.pathsep.join(str(d) for d in path)]
        # A module's sources, each once: the external root is below the other.
        write_argfile(OUT / "processor.args", args + files)
        r = subprocess.run(["javac", "-J-Xmx2g", f"@{OUT / 'processor.args'}"],
                           capture_output=True, text=True)
        (OUT / "processor.log").write_text(r.stdout + r.stderr, encoding="utf-8")
        # Types that are not built are errors of this pass, which only runs
        # the processor; the real compilation reports them. Every class the
        # processor is for must have its output.
        want = set()
        for f in files:
            text = f.read_text(encoding="utf-8")
            pkg = package_of(f)
            want |= {f"{pkg}.{c}" for c in re.findall(
                r"^\s*@SafeParcelable\.Class\(\s*creator\s*=\s*\"(\w+)\"", text, re.M)}
        have = {f.relative_to(out).as_posix()[:-5].replace("/", ".") for f in out.rglob("*.java")}
        if not want or want - have:
            raise SystemExit(f"{x['class']}: not written: {sorted(want - have)[:10]} "
                             f"(see {OUT / 'processor.log'})")
        log(f"{x['class']}: {len(have)} classes")
    return out


def gen_sysprop(gen, sources):
    out = gen / "sysprop"
    if out.is_dir():
        shutil.rmtree(out)
    files = [f for e in sources for d in e.get("sysprop", []) for f in sorted(dep_dir(e, d).glob("*.sysprop"))]
    run([sys.executable, "-I", HERE / "gen_sysprop.py", out] + files)
    return out


def minimized_mime_types(text, vendor=False):
    """A mime.types file in the minimized form DefaultMimeMapFactory reads,
    as the mimemap genrules write it: comments stripped, whitespace
    normalized, lines without an extension dropped; vendor files get '?'
    before every field (their mappings never override)."""
    out = []
    for line in text.splitlines():
        fields = line.split("#", 1)[0].split()
        if len(fields) < 2:
            continue
        if vendor:
            fields = [f if f.startswith("?") else "?" + f for f in fields]
        out.append(" ".join(fields))
    return ("\n".join(out) + "\n").encode("utf-8") if out else b""


def java_resources(sources):
    """Java resources of the framework's static libraries, by jar: the
    sources.toml entries' `resources` ({dir, files, prefix, format}), as
    Soong's java_resources and genrule jars put them next to the classes."""
    res = {}
    for e in sources:
        for r in e.get("resources", []):
            root = dep_dir(e, r["dir"])
            for name in r["files"]:
                if any(c in name for c in "*?["):
                    # A pattern (Soong's java_resource_dirs): every file it
                    # matches but Java sources, at its path below the root.
                    for p in sorted(root.glob(name)):
                        # Not the download stamp (".commit") of the dep's directory.
                        if p.is_file() and p.suffix != ".java" and p.name != ".commit":
                            res.setdefault(e["jar"], []).append(
                                (r.get("prefix", "") + p.relative_to(root).as_posix(),
                                 p.read_bytes()))
                    continue
                data = (root / name).read_bytes()
                fmt = r.get("format")
                if fmt in ("mime.types", "vendor.mime.types"):
                    data = minimized_mime_types(data.decode("utf-8"), fmt == "vendor.mime.types")
                res.setdefault(e["jar"], []).append((r.get("prefix", "") + Path(name).name, data))
    return res


def add_resources(jar, entries):
    with zipfile.ZipFile(jar, "a", zipfile.ZIP_DEFLATED) as z:
        for name, data in sorted(entries):
            z.writestr(zipfile.ZipInfo(name, date_time=(2008, 1, 1, 0, 0, 0)), data)


def dep_dir(e, d):
    if e.get("local"):
        return AOSP / e["project"] / d
    return DEPS / e["project"] / d


# --- javac / d8 -------------------------------------------------------------------


def write_argfile(path, args):
    with open(path, "w", encoding="utf-8", newline="\n") as f:
        for a in args:
            f.write('"' + str(a).replace("\\", "/") + '"\n')


def source_key(path):
    """'pkg/dir/File.java' of a source file, from its package declaration."""
    pkg = package_of(Path(path))
    return (pkg.replace(".", "/") + "/" if pkg else "") + Path(path).name


def javac(explicit, sourcepath, classes_jar):
    """javac through JarJavac.java, which writes the classes into a jar:
    some class names differ only in case, which a directory on Windows
    cannot hold."""
    args = [
        "-encoding", "UTF-8",
        "-source", JAVA_VERSION, "-target", JAVA_VERSION,
        "--system=none",
        "--module-path", boot_module(),
        "--add-modules", "java.base",
        # libcore.net.http.Dns extends okhttp.jar's (java_base_classes).
        "--add-reads", "java.base=ALL-UNNAMED",
    ] + boot_exports() + [
        "-XDstringConcat=inline",
        "-g",
        "-nowarn", "-Xlint:none", "-Xmaxerrs", "100000",
        "-proc:none",
        "-implicit:class",
        "-classpath", os.pathsep.join(str(j) for j in PROVIDER_CLASSES),
        "-sourcepath", os.pathsep.join(str(d) for d in sourcepath),
    ] + explicit
    write_argfile(OUT / "javac.args", args)
    t = time.time()
    # ANDRUNA_JAVAC_HEAP caps javac's heap on a machine short of memory.
    heap = os.environ.get("ANDRUNA_JAVAC_HEAP", "4g")
    r = subprocess.run(["java", f"-Xmx{heap}", HERE / "JarJavac.java", classes_jar,
                        f"@{OUT / 'javac.args'}"],
                       capture_output=True, text=True)
    (OUT / "javac.log").write_text(r.stdout + r.stderr, encoding="utf-8")
    errors = [ln for ln in (r.stdout + r.stderr).splitlines() if ": error: " in ln]
    log(f"javac: exit {r.returncode}, {len(errors)} errors, {time.time() - t:.0f} s")
    return r.returncode == 0, r.stdout + r.stderr, time.time() - t


ABSENT = OUT / "absent"


def absent_modules(explicit, origin, report):
    """absent.py on the framework's sources: copies with the calls into
    modules that are not built changed go to out/framework/absent."""
    import absent
    if ABSENT.is_dir():
        shutil.rmtree(ABSENT)
    report.setdefault("absent_modules", [])
    names =[q.rsplit(".", 1)[1] for q, _ in absent.QUERIES]

    def is_absent(q):
        return origin.get(q.replace(".", "/") + ".java") is None

    provider_classes = set()
    for j in PROVIDER_CLASSES:
        with zipfile.ZipFile(j) as z:
            provider_classes.update(n[:-len(".class")] for n in z.namelist()
                                    if n.endswith(".class"))

    def is_built_type(q):
        """Whether a referenced type is in a jar the process has: the
        framework's own sources, the boot class path, java.lang."""
        parts = q.split(".")
        for n in range(len(parts), 0, -1):
            path = "/".join(parts[:n])
            if origin.get(path + ".java") is not None:
                return True
            if (BOOT_CLASSES / (path + ".class")).is_file() or path in provider_classes:
                return True
        return (BOOT_CLASSES / "java" / "lang" / (parts[-1] + ".class")).is_file()

    out = []
    for f in explicit:
        text = Path(f).read_text(encoding="utf-8", errors="replace")
        if ("Initializer" not in text and "registerService(" not in text
                and not any(n in text for n in names)):
            out.append(f)
            continue
        new, done = absent.transform(text, is_absent, is_built_type)
        if new is None:
            out.append(f)
            continue
        key = source_key(f)
        dest = ABSENT / key
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_text(new, encoding="utf-8", newline="\n")
        out.append(dest)
        for desc, why in done:
            report["absent_modules"].append({"class": key[:-5].replace("/", "."),
                                             "call": desc, "reason": why})
    log(f"absent modules: {len(report['absent_modules'])} calls changed")
    return out


MODULE_SERVICES = OUT / "module-services"


def module_services(sources, report):
    """A source root, first on the source path, with copies of the
    initializers (`*Initializer*.java`) of the modules compiled into
    framework.jar when referenced (`implicit`) that list the services
    Andruna runs (`services`): their registrations of other services are
    left out (absent.keep_registrations, ADR 0075)."""
    import absent
    report.setdefault("absent_modules", [])
    if MODULE_SERVICES.is_dir():
        shutil.rmtree(MODULE_SERVICES)
    MODULE_SERVICES.mkdir(parents=True)
    for e in sources:
        if "services" not in e:
            continue
        allowed = set(e["services"])
        for d in e.get("implicit", []):
            for f in sorted(dep_dir(e, d).rglob("*Initializer*.java")):
                new, done = absent.keep_registrations(f.read_text(encoding="utf-8"), allowed)
                if new is None:
                    continue
                key = source_key(f)
                dest = MODULE_SERVICES / key
                dest.parent.mkdir(parents=True, exist_ok=True)
                dest.write_text(new, encoding="utf-8", newline="\n")
                for desc, why in done:
                    report["absent_modules"].append({"class": key[:-5].replace("/", "."),
                                                     "call": desc, "reason": why})
    return MODULE_SERVICES


def api_roots(implicit_roots, explicit, services_root, report):
    """The source files of the implicit roots whose top-level class is a
    public API class (api.toml) and that are not compiled already: the
    copy of module_services where it made one."""
    import api_check
    public = set()
    for f in api_check.api_files(fetch_url):
        public.update(c.split("$", 1)[0] for c in api_check.api_classes(f))
    have = {source_key(f) for f in explicit}
    out = []
    for root, _ in implicit_roots:
        for f in sorted(root.rglob("*.java")):
            key = source_key(f)
            if key in have or key[:-len(".java")] not in public:
                continue
            have.add(key)
            copy = services_root / key
            out.append(copy if copy.is_file() else f)
    report["api_roots"] = len(out)
    log(f"api roots: {len(out)} public classes of modules compiled when referenced")
    return out


def check_api(jars, report):
    """api_check.py on the jars just built and the core libraries: every
    public API class is on the boot class path, or listed in
    api-absent.txt."""
    out = OUT / "api-check.json"
    r = subprocess.run([sys.executable, "-I", HERE / "api_check.py", "--report", out]
                       + [a for j in jars + BOOT_JARS + PROVIDER_JARS for a in ("--jar", j)],
                       capture_output=True, text=True)
    print(r.stdout, end="", flush=True)
    res = json.loads(out.read_text(encoding="utf-8"))
    report["api_check"] = {"api_classes": res["api_classes"], "missing": len(res["missing"]),
                           "unexpected": res["unexpected"]}
    if r.returncode != 0:
        raise SystemExit(f"public API classes missing from the boot class path "
                         f"({len(res['unexpected'])}; {out}): build them or list them in "
                         f"aosp/framework/api-absent.txt with the reason")


def check_members(class_jars, report):
    """api_members.py on the classes just built: every member of the public
    API is built, or listed in api-stubbed.txt with the reason. The list of
    all methods that are not built, public or not, is stubbed.json."""
    out = OUT / "stubbed.json"
    core = [S1 / "java" / "classes" / f"{j}-classes.jar" for j in ("core-oj", "core-libart", "core-icu4j")]
    r = subprocess.run([sys.executable, "-I", HERE / "api_members.py", "--report", out]
                       + [a for j in class_jars + core + PROVIDER_CLASSES for a in ("--jar", j)],
                       stdout=subprocess.PIPE, text=True)
    print(r.stdout, end="", flush=True)
    if not out.is_file():
        raise SystemExit("api_members.py failed")
    res = json.loads(out.read_text(encoding="utf-8"))
    report["stubbed_methods"] = len(res["stubbed"])
    report["stubbed_public"] = len(res["public"])
    if r.returncode != 0:
        raise SystemExit(f"public API members are not built ({out}): add what they need "
                         f"(sources.toml), or list them in aosp/framework/api-stubbed.txt "
                         f"with the reason")


REPAIRED = OUT / "repaired"
REPAIRED_SP = OUT / "repaired-sourcepath"


def repair_round(log_text, explicit, sourcepath, report):
    """Applies repair.py to every file with errors; returns the new explicit
    list. Repaired copies of explicit files go to out/framework/repaired, of
    source path files to a root that comes first on the source path."""
    import repair
    errs, spelled = {}, {}
    for path, line, col, msg in repair.parse_errors(log_text):
        k = os.path.normcase(os.path.abspath(path))
        spelled.setdefault(k, os.path.abspath(path))
        errs.setdefault(k, []).append((line, col, msg))
    explicit_idx = {os.path.normcase(str(Path(f).resolve())): i for i, f in enumerate(explicit)}
    changed = 0
    for path, el in sorted(errs.items()):
        src = Path(spelled[path])
        text = src.read_text(encoding="utf-8", errors="replace")
        new, done, unhandled = repair.repair(text, el)
        key = source_key(src)
        for desc, reason in done:
            report["not_built"].append({"class": key[:-5].replace("/", "."), "member": desc,
                                        "reason": reason})
        for desc, reason in unhandled:
            report["not_built_unhandled"].append({"class": key, "member": desc, "reason": reason})
        if new is None:
            # The file's top-level type cannot be built: it is left out.
            changed += 1
            if path in explicit_idx:
                explicit[explicit_idx[path]] = None
            else:
                dest = REPAIRED_SP / key
                dest.parent.mkdir(parents=True, exist_ok=True)
                # An empty compilation unit hides the source path copy.
                pkg = key.rsplit("/", 1)[0].replace("/", ".") if "/" in key else ""
                dest.write_text(f"package {pkg};\n" if pkg else "", encoding="utf-8", newline="\n")
            continue
        if new == text:
            continue
        changed += 1
        if path in explicit_idx:
            dest = REPAIRED / key
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_text(new, encoding="utf-8", newline="\n")
            explicit[explicit_idx[path]] = dest
        else:
            dest = REPAIRED_SP / key
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_text(new, encoding="utf-8", newline="\n")
    explicit[:] = [f for f in explicit if f is not None]
    log(f"repair: {changed} files changed")
    return changed


sys.path.insert(0, str(ROOT / "spikes" / "s1" / "java"))
from build_boot import class_source_file  # noqa: E402


def split_classes(classes, origin):
    """{jar name: [(entry, bytes)]} by the source file each class came from;
    classes of compile-only sources (origin None) are dropped."""
    jars, unplaced = {}, []
    with zipfile.ZipFile(classes) as z:
        items = [(n, z.read(n)) for n in sorted(z.namelist()) if n.endswith(".class")]
    for _, data in items:
        name, src = class_source_file(data)
        pkg = name.rsplit("/", 1)[0] + "/" if "/" in name else ""
        key = pkg + (src or name.split("/")[-1].split("$")[0] + ".java")
        if key not in origin:
            unplaced.append(key)
            continue
        if origin[key] is None:
            continue
        jars.setdefault(origin[key], []).append((name + ".class", data))
    if unplaced:
        raise SystemExit(f"classes from unknown sources: {sorted(set(unplaced))[:20]}")
    return jars


def write_jar(path, entries):
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
        for name, data in sorted(entries):
            z.writestr(zipfile.ZipInfo(name, date_time=(2008, 1, 1, 0, 0, 0)), data)


def d8(classes_jar, out_jar, classpath):
    cmd = ["java", "-Xmx3g", "-cp", D8_JAR, "com.android.tools.r8.D8",
           "--release", "--android-platform-build", "--min-api", MIN_API,
           "--output", out_jar]
    for j in BOOT_JARS + PROVIDER_JARS:
        cmd += ["--lib", j]
    for c in classpath:
        cmd += ["--classpath", c]
    cmd.append(classes_jar)
    run(cmd)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--skip-res", action="store_true", help="reuse framework-res and R.java")
    ap.add_argument("--skip-aidl", action="store_true", help="reuse the generated AIDL sources")
    ap.add_argument("--keep-repairs", action="store_true",
                    help="start from the last build's repaired sources (same inputs only)")
    args = ap.parse_args()
    if not D8_JAR.is_file() or ("ANDRUNA_AAPT2" not in os.environ and not AAPT2.is_file()):
        # The pinned, checksummed build-tools download of build_boot.py (a
        # boot class path from the guest farm comes without it).
        sys.path.insert(0, str(ROOT / "spikes" / "s1" / "java"))
        import build_boot  # noqa: E402
        build_boot.ensure_build_tools()
    for p in [AIDL, AAPT2, D8_JAR, BOOT_CLASSES] + BOOT_JARS + PROVIDER_CLASSES + PROVIDER_JARS:
        if not Path(p).exists():
            raise SystemExit(f"missing input {p} (see the usage notes in this script)")
    OUT.mkdir(parents=True, exist_ok=True)
    gen = OUT / "gen"
    gen.mkdir(exist_ok=True)
    report = {"aidl_skipped": []}
    t0 = time.time()

    sources = load_sources()
    fetch_sources(sources)
    base_classes = java_base_classes(sources)
    ACONFIG_PROJECTS.extend(dep_dir(e, d) for e in sources for d in e.get("aconfig", []))

    java, aidl, missing, generated, tree = universe()
    report["filegroups_not_fetched"] = missing
    report["generated_filegroups"] = generated
    log(f"universe: {len(java)} java, {len(aidl)} aidl; {len(missing)} filegroups of projects "
        f"not fetched")

    # AIDL of other projects: compiled into the jar the entry names, or
    # compile-only; aidl_include directories are import roots only.
    extra_aidl, aidl_jar, aidl_args = [], {}, {}
    for e in sources:
        for d in e.get("aidl", []):
            for f in sorted(dep_dir(e, d).rglob("*.aidl")):
                extra_aidl.append(f)
                aidl_jar[f] = e.get("jar", "stub")
        # Some files of an AIDL root (a Soong filegroup or aidl_interface
        # srcs); the root is an import root for the rest.
        for x in e.get("aidl_files", []):
            root = dep_dir(e, x["dir"])
            for pattern in x["files"]:
                for f in sorted(root.glob(pattern)):
                    extra_aidl.append(f)
                    aidl_jar[f] = e.get("jar", "stub")
        for v in e.get("aidl_versioned", []):
            root = dep_dir(e, v["dir"])
            h = root / ".hash"
            hashes = h.read_text(encoding="utf-8").split() if h.is_file() else []
            # As Soong for platform code; some types (ParcelableHolder) need
            # a newer version than aidl's default.
            extra = ["--structured", f"--version={v['version']}", "--min_sdk_version=current"]
            if e.get("stability"):
                extra.append(f"--stability={e['stability']}")
            if hashes:
                extra.append(f"--hash={hashes[-1]}")
            for f in sorted(root.rglob("*.aidl")):
                extra_aidl.append(f)
                aidl_jar[f] = e.get("jar", "stub")
                aidl_args[f] = extra
    # Types Soong declares to every AIDL file of the module through the
    # preprocessed framework.aidl (`-p`): files that use them without an
    # import compile only so.
    for i, e in enumerate(sources):
        if not e.get("aidl_preprocessed"):
            continue
        pre = gen / f"preprocessed-{i}-{e['project'].replace('/', '_')}.aidl"
        pre.write_text("".join(f"parcelable {t};\n" for t in e["aidl_preprocessed"]),
                       encoding="utf-8")
        for d in e.get("aidl", []):
            for f in sorted(dep_dir(e, d).rglob("*.aidl")):
                aidl_args[f] = aidl_args.get(f, []) + [f"-p{pre}"]
    include_roots = ([dep_dir(e, d) for e in sources for d in e.get("aidl_include", [])]
                     + [dep_dir(e, x["dir"]) for e in sources for x in e.get("aidl_files", [])])

    if args.skip_aidl and (gen / "aidl").is_dir():
        aidl_out = gen / "aidl"
        fix_aidl_output(aidl_out)
        prev = OUT / "report.json"
        if prev.is_file():
            report["aidl_skipped"] = json.loads(prev.read_text())["aidl_skipped"]
    else:
        aidl_out = gen_aidl(gen, aidl + extra_aidl, report, include_roots, aidl_args)
    if args.skip_res and (gen / "R").is_dir():
        r_java, apk = gen / "R", OUT / "framework-res.apk"
    else:
        r_java, apk = build_res(gen)
    gen_dirs = [gen_messagequeue(gen), aidl_out, gen_aconfig(gen), gen_logtags(gen), r_java,
                gen_javastream(gen, tree, report), gen_statslog(gen, tree, generated, report, sources),
                gen_sysprop(gen, sources), gen_nano(gen, sources), gen_xsd(gen, sources),
                gen_device_protos(gen, sources), gen_expresslog(gen), gen_hidl(gen, sources),
                gen_systemfeatures(gen, java), gen_cachedproperty(gen, java)]
    gen_java = [f for d in gen_dirs if d.name != "aconfig" for f in d.rglob("*.java")]

    # Java of other projects.
    dep_java = {}
    stub_roots = [HERE / "stubs"]
    stubsrc = OUT / "stubsrc"
    implicit_roots = []
    for e in sources:
        for d in e.get("implicit", []):
            root = dep_dir(e, d)
            if e.get("rename"):
                root = renamed_root(e, root)
            implicit_roots.append((root, e["jar"]))
        for d in e.get("java", []):
            root = dep_dir(e, d)
            if e.get("rename"):
                root = renamed_root(e, root)
            if e.get("jar", "stub") == "stub":
                out = stubsrc / e["project"] / d
                if not (out / ".done").is_file() or (out / ".done").read_text() != e["commit"]:
                    if out.is_dir():
                        shutil.rmtree(out)
                    run([sys.executable, "-I", HERE / "stubgen.py", out, root])
                    (out / ".done").write_text(e["commit"], encoding="utf-8")
                stub_roots.append(out)
            else:
                for f in sorted(root.rglob("*.java")):
                    dep_java[f] = e["jar"]
        # Some files of a package root (a Soong filegroup), always compiled.
        for x in e.get("java_files", []):
            root = dep_dir(e, x["dir"])
            for pattern in x["files"]:
                for f in sorted(root.glob(pattern)):
                    dep_java[f] = e["jar"]
    stub_java = [f for r in stub_roots for f in r.rglob('*.java')]
    implicit_java = [f for r, _ in implicit_roots for f in r.rglob("*.java")]
    gen_dirs.append(gen_aconfig_from_uses(
        gen, java + gen_java + list(dep_java) + implicit_java + stub_java, report))
    gen_dirs.append(gen_annotation_processors(
        gen, sources, [FW / "core" / "java", FW / "graphics" / "java", MODULES_UTILS / "java"]
        + gen_dirs + [r for r, _ in implicit_roots] + stub_roots))
    gen_java += sorted(gen_dirs[-1].rglob("*.java"))

    # Which jar each source belongs to, by 'package/File.java'. Compile-only
    # sources map to None; framework sources win over a stub of the same class.
    origin = {}
    for root in stub_roots:
        for f in root.rglob("*.java"):
            origin[source_key(f)] = None
    for f in [MODULES_UTILS / "java"]:
        for s in f.rglob("*.java"):
            origin[source_key(s)] = "framework"
    for root, jar in implicit_roots:
        for s in root.rglob("*.java"):
            origin[source_key(s)] = jar
    for f, jar in dep_java.items():
        origin[source_key(f)] = jar
    aidl_gen_jar = {}
    for f, jar in aidl_jar.items():
        aidl_gen_jar[source_key(f).replace(".aidl", ".java")] = None if jar == "stub" else jar
    explicit = []
    for d in gen_dirs:
        for f in d.rglob("*.java"):
            k = source_key(f)
            origin[k] = aidl_gen_jar.get(k, "framework") if d == aidl_out else "framework"
            if origin[k] is not None:
                explicit.append(f)
    for f in java:
        origin[source_key(f)] = "framework"
        explicit.append(f)
    explicit += [f for f, jar in dep_java.items()]
    services_root = module_services(sources, report)
    # Every public API class of a module compiled when referenced
    # (implicit) is compiled: apps name public classes that nothing in the
    # framework references (MediaParser, CaptivePortal).
    explicit += api_roots(implicit_roots, explicit, services_root, report)
    # Calls into mainline modules that are not built (compile-only stubs or
    # not fetched): their service registrations are left out (ADR 0075).
    explicit = absent_modules(explicit, origin, report)
    # The framework's own static libraries (modules-utils) and the
    # compile-only stubs come in through the source path when referenced.
    sourcepath = ([services_root, MODULES_UTILS / "java", aidl_out]
                  + [r for r, _ in implicit_roots] + stub_roots)
    (OUT / "origin.json").write_text(json.dumps(origin, indent=0, sort_keys=True), encoding="utf-8")

    classes = OUT / "all-classes.jar"
    saved = OUT / "explicit.json"
    if args.keep_repairs and saved.is_file() and REPAIRED.is_dir():
        # The sources as the last build repaired them (same inputs).
        explicit = [Path(f) for f in json.loads(saved.read_text(encoding="utf-8"))]
        prev = OUT / "report.json"
        if prev.is_file():
            old = json.loads(prev.read_text(encoding="utf-8"))
            report["not_built_previous"] = old.get("not_built", []) + old.get("not_built_previous", [])
    else:
        for d in (REPAIRED, REPAIRED_SP):
            if d.is_dir():
                shutil.rmtree(d)
    REPAIRED_SP.mkdir(parents=True, exist_ok=True)
    sourcepath = [REPAIRED_SP] + sourcepath
    report["not_built"], report["not_built_unhandled"] = [], []
    secs = 0
    for rnd in range(40):
        ok, javac_log, s = javac(explicit, sourcepath, classes)
        secs += s
        if ok:
            break
        if not repair_round(javac_log, explicit, sourcepath, report):
            errors = [ln for ln in javac_log.splitlines() if ": error: " in ln]
            log("\n".join(errors[:40]))
            raise SystemExit(f"javac failed with {len(errors)} errors that repair.py does not "
                             f"handle; full log in {OUT / 'javac.log'}")
    else:
        raise SystemExit("javac still fails after 40 repair rounds")
    report["javac_rounds"] = rnd + 1
    saved.write_text(json.dumps([str(f) for f in explicit]), encoding="utf-8")
    jars = split_classes(classes, origin)
    jars.setdefault("framework", []).extend(base_classes)
    log(f"javac: {sum(len(v) for v in jars.values())} classes in {secs:.0f} s")
    built = {}
    cjars = {}
    for name, entries in jars.items():
        cj = OUT / f"{name}-classes.jar"
        write_jar(cj, entries)
        cjars[name] = cj
    resources = java_resources(sources)
    stub_jar = OUT / "compile-only-classes.jar"
    shutil.copy2(classes, stub_jar)
    for name, cj in cjars.items():
        jar = OUT / f"{name}.jar"
        d8(cj, jar, [stub_jar])
        add_resources(jar, resources.get(name, []))
        built[name] = {"classes": len(jars[name]), "bytes": jar.stat().st_size}
    report.update({
        "jars": built,
        "universe_java": len(java),
        "universe_aidl": len(aidl),
        "framework_res_apk_bytes": apk.stat().st_size,
        "javac_seconds": round(secs),
        "seconds": round(time.time() - t0),
    })
    (OUT / "report.json").write_text(json.dumps(report, indent=1), encoding="utf-8")
    check_api([OUT / f"{name}.jar" for name in built], report)
    check_members(list(cjars.values()), report)
    (OUT / "report.json").write_text(json.dumps(report, indent=1), encoding="utf-8")
    for name, b in built.items():
        log(f"wrote {OUT / (name + '.jar')}: {b['classes']} classes, {b['bytes']} bytes")
    log(f"wrote {apk} ({apk.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
