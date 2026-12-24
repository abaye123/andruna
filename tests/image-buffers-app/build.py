"""Builds image_buffers.apk (x86_64) from src/: the Android NDK's clang builds
the library, and tests/headless-activity/build.py's steps (aapt2, javac, d8,
zipalign, apksigner with a key made for the run) do the rest, with the clip
of tests/media-codec-app stored uncompressed (`cargo run -p andruna-media
--bin andruna-audio -- clip <path>`: Windows' own H.264 and AAC encoders, ADR
0150). The APK is committed so crates/andruna-sysd/tests/image_buffers_app.rs
needs neither SDK nor NDK. Rerun this script only to change the app.

usage: python tests/image-buffers-app/build.py
       (needs ANDROID_NDK_HOME or an NDK in the SDK's ndk/ directory)
"""

import glob
import importlib.util
import os
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.normpath(os.path.join(HERE, "..", ".."))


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
    scratch = os.path.join(ROOT, "out", "image-buffers-app")
    os.makedirs(scratch, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="parts-", dir=scratch) as work:
        lib = os.path.join(work, "libimagebuffers.so")
        b.run(ndk_clang(), "--target=x86_64-linux-android31", "-shared", "-fPIC", "-O2", "-s",
              "-Wall", "-Wextra", "-Werror", "-Wl,-soname,libimagebuffers.so",
              "-Wl,-z,max-page-size=16384",
              os.path.join(HERE, "src", "jni", "imagebuffers.c"), "-o", lib,
              "-landroid", "-lmediandk", "-lEGL", "-lGLESv2")
        clip = os.path.join(work, "clip.mp4")
        subprocess.run(["cargo", "run", "-q", "-p", "andruna-media", "--bin", "andruna-audio",
                        "--", "clip", clip, "--width", "160", "--height", "120", "--fps", "30",
                        "--frames", "30", "--hz", "1000"], cwd=ROOT, check=True)
        b.build(os.path.join(HERE, "src"), os.path.join(HERE, "image_buffers.apk"),
                "image-buffers-app",
                extra=[("assets/clip.mp4", clip), ("lib/x86_64/libimagebuffers.so", lib)])


if __name__ == "__main__":
    main()
