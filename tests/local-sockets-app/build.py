"""Builds the apps of crates/andruna-sysd/tests/local_sockets_app.rs from
src/ and jni/ (ADR 0272):

  sockets.apk        org.andruna.sockets
  sockets-other.apk  org.andruna.sockets.other, the same app under another
                     package, so that its sockets have the same names

Each has lib/x86_64/liblocalsocket.so and liblocaltalk.so, a program that
the app starts from its library directory. Both are Android ELF files built
with llvm-mingw's clang against the guest bionic sysroot.

usage: python tests/local-sockets-app/build.py
       (what tests/headless-activity/build.py needs, llvm-mingw
       (ANDRUNA_LLVM_MINGW, default C:/tools/llvm-mingw), the guest sysroot
       in out/ (cargo xtask fetch-guest --stage sysroot) and the AOSP headers
       (ANDRUNA_AOSP_DIR, default third_party/aosp, else the shared
       guest-dev checkout))
"""

import importlib.util
import shutil
import subprocess
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]


def load(name):
    """tests/<name>/build.py, whose functions this script uses."""
    path = HERE.parent / name / "build.py"
    spec = importlib.util.spec_from_file_location(name.replace("-", "_") + "_build", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def main():
    apk, native = load("headless-activity"), load("native-app")
    clang = native.LLVM_MINGW / "bin" / "clang.exe"
    sysroot = native.GUEST / "sysroot"
    lib = sysroot / "usr" / "lib"
    rt = next((native.LLVM_MINGW / "lib" / "clang").glob(
        "*/lib/linux/libclang_rt.builtins-x86_64.a"))
    scratch = ROOT / "out" / "local-sockets"
    scratch.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix="native-", dir=scratch))
    try:
        def link(out, kind, start, end):
            cmd = [clang, f"--target={native.ARCHES['x64'][0]}", "-fuse-ld=lld", "-O2",
                   f"--sysroot={sysroot}", "-nostdlib", "-Wall", "-Werror",
                   "-Wno-nullability-completeness", "-Wl,--build-id=sha1",
                   "-Wl,-z,max-page-size=16384", *kind,
                   "-I", native.aosp_dir() / "libnativehelper" / "include_jni",
                   lib / start, HERE / "jni" / "localsocket.c", f"-L{lib}", "-lc", rt,
                   lib / end, "-o", work / out]
            print(" ".join(str(c) for c in cmd), flush=True)
            subprocess.run([str(c) for c in cmd], check=True)

        link("liblocalsocket.so", ["-fPIC", "-shared", "-Wl,-soname,liblocalsocket.so"],
             "crtbegin_so.o", "crtend_so.o")
        link("liblocaltalk.so", ["-DPROGRAM", "-fPIE", "-pie",
                                 "-Wl,--dynamic-linker=/system/bin/linker64"],
             "crtbegin_dynamic.o", "crtend_android.o")
        libs = [(f"lib/x86_64/{n}", str(work / n))
                for n in ("liblocalsocket.so", "liblocaltalk.so")]
        src = str(HERE / "src")
        apk.build(src, str(HERE / "sockets.apk"), "local-sockets", libs)
        apk.build(src, str(HERE / "sockets-other.apk"), "local-sockets", libs,
                  ["--rename-manifest-package", "org.andruna.sockets.other"])
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
