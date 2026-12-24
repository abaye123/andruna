"""Builds ndkfonts.apk (x86_64) and ndkfonts-arm64.apk (the same as a package of
its own, org.andruna.ndkfonts.arm64) from src/: the Android NDK's clang
builds the library against the NDK's own stub of libandroid.so,
and tests/headless-activity/build.py's steps (aapt2, javac, d8, zipalign,
apksigner with a key made for the run) do the rest. The APKs are committed so
crates/andruna-sysd/tests/ndk_fonts_app.rs needs neither SDK nor NDK. Rerun
this script only to change the app.

usage: python tests/ndk-fonts-app/build.py
       (needs ANDROID_NDK_HOME or an NDK in the SDK's ndk/ directory)
"""

import glob
import importlib.util
import os
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))


def ndk_clang():
    root = os.environ.get("ANDROID_NDK_HOME")
    if not root:
        sdk = os.environ.get("ANDROID_HOME") or os.path.join(
            os.environ.get("LOCALAPPDATA", ""), "Android", "Sdk")
        found = sorted(glob.glob(os.path.join(sdk, "ndk", "*")),
                       key=lambda p: [int(n) for n in os.path.basename(p).split(".")])
        if not found:
            sys.exit("no Android NDK: set ANDROID_NDK_HOME")
        root = found[-1]
    return os.path.join(root, "toolchains", "llvm", "prebuilt", "windows-x86_64", "bin", "clang.exe")


def main():
    spec = importlib.util.spec_from_file_location(
        "headless_build", os.path.join(HERE, "..", "headless-activity", "build.py"))
    b = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(b)
    scratch = os.path.join(HERE, "..", "..", "out", "ndk-fonts-app")
    os.makedirs(scratch, exist_ok=True)
    arm64 = ("--rename-manifest-package", "org.andruna.ndkfonts.arm64")
    for target, abi, apk, link_args in (
            ("x86_64-linux-android31", "x86_64", "ndkfonts.apk", ()),
            ("aarch64-linux-android31", "arm64-v8a", "ndkfonts-arm64.apk", arm64)):
        with tempfile.TemporaryDirectory(prefix="jni-", dir=scratch) as work:
            lib = os.path.join(work, "libndkfonts.so")
            b.run(ndk_clang(), f"--target={target}", "-shared", "-fPIC", "-O2", "-s",
                  "-Wall", "-Wextra", "-Werror", "-Wl,-soname,libndkfonts.so",
                  "-Wl,-z,max-page-size=16384",
                  os.path.join(HERE, "src", "jni", "ndkfonts.c"), "-o", lib, "-landroid")
            b.build(os.path.join(HERE, "src"), os.path.join(HERE, apk), "ndk-fonts-app",
                    extra=[(f"lib/{abi}/libndkfonts.so", lib)], link_args=link_args)


if __name__ == "__main__":
    main()
