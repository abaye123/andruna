"""Builds dns.apk from src/ and jni/ with tests/headless-activity/build.py's
steps (aapt2, javac, d8, zipalign, apksigner with a key made for the run) and
one native library, linked as tests/native-app/build.py links its own. The
APK is committed so crates/andruna-sysd/tests/dns_queries.rs needs no SDK;
rerun this script only to change the app.

usage: python tests/dns-app/build.py
  (needs also llvm-mingw, the guest sysroot in out/ and the AOSP headers, as
  tests/native-app/build.py)
"""

import importlib.util
import shutil
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent


def load(path):
    spec = importlib.util.spec_from_file_location(path.parent.name.replace("-", "_"), path)
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


def build_native(work):
    n = load(HERE.parent / "native-app" / "build.py")
    clang = n.LLVM_MINGW / "bin" / "clang.exe"
    lib = n.GUEST / "sysroot" / "usr" / "lib"
    rt = next((n.LLVM_MINGW / "lib" / "clang").glob("*/lib/linux/libclang_rt.builtins-x86_64.a"))
    link = [clang, "--target=x86_64-linux-android29", "-fuse-ld=lld", "-shared", "-nostdlib"]
    # A link-time stand-in: an app links against libandroid.so by name only.
    empty = work / "empty.c"
    empty.write_text("", encoding="utf-8")
    n.run(*link, "-Wl,-soname,libandroid.so", empty, "-o", work / "libandroid.so")
    out = work / "libdnstest.so"
    aosp = n.aosp_dir()
    n.run(*link, "-O2", "-fPIC", f"--sysroot={n.GUEST / 'sysroot'}", "-Wall", "-Werror",
          "-Wno-nullability-completeness", "-Wl,-soname,libdnstest.so",
          "-Wl,-z,max-page-size=16384",
          "-I", aosp / "libnativehelper" / "include_jni",
          "-I", aosp / "frameworks" / "native" / "include",
          lib / "crtbegin_so.o", HERE / "jni" / "dnstest.c", f"-L{work}", f"-L{lib}",
          "-Wl,--no-as-needed", "-landroid", "-lc", rt, lib / "crtend_so.o", "-o", out)
    return out


def main():
    scratch = HERE.parents[1] / "out" / "dns-app"
    scratch.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix="native-", dir=scratch))
    try:
        so = build_native(work)
        load(HERE.parent / "headless-activity" / "build.py").build(
            str(HERE / "src"), str(HERE / "dns.apk"), "dns-app",
            extra=[("lib/x86_64/libdnstest.so", str(so))])
    finally:
        shutil.rmtree(work)


if __name__ == "__main__":
    main()
