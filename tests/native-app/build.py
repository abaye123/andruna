"""Builds the native test APKs from src/ and jni/ (ADR 0112):

  native.apk         org.andruna.nativeapp, native libraries extracted at
                     install (extractNativeLibs="true", compressed in the APK)
  native-mapped.apk  org.andruna.nativeapp.mapped, extractNativeLibs="false":
                     the libraries are stored page aligned and the linker
                     maps them from base.apk!/lib/x86_64

  native-arm64.apk   org.andruna.nativeapp.arm64, the same app with arm64
                     libraries only (lib/arm64-v8a), extracted at install:
                     on x64 they run through the arm64 translator
                     (andruna-xlate, ADR 0118)
  native-arm64-mapped.apk  org.andruna.nativeapp.arm64.mapped, the same with
                     extractNativeLibs="false", as browsers ship their arm64
                     libraries (ADR 0198); andruna-pkg extracts a translated
                     ABI's libraries all the same (ADR 0112)

The first two hold lib/x86_64/libnativetest.so (JNI_OnLoad, RegisterNatives, a
dependency on libnativedep.so and liblog.so), libnativedep.so and
libnativeactivity.so (a NativeActivity drawing with EGL and GLES 2),
libnativendk.so (the NDK's media library and android_dlopen_ext, ADR 0198)
and the libnativeext.so it opens, plus assets/hello.txt and assets/clip.mp4
(30 H.264 frames of flat gray and a second of an AAC tone, made by
`cargo run -p andruna-media --bin andruna-audio -- clip <path>`).

The native libraries are Android ELF objects built with llvm-mingw's clang
against the guest bionic sysroot, as an NDK build links them: against the
system's liblog.so, libandroid.so, libEGL.so, libGLESv2.so,
libmediandk.so, libsync.so and libamidi.so by soname.
aapt2 links the manifest, javac and d8 build classes.dex, zipalign aligns
(-p: shared objects page aligned), and apksigner signs (schemes v2 and v3)
with a key generated for this run. The APKs are committed so
crates/andruna-sysd/tests/native_app.rs needs no SDK; rerun this script
only to change the app.

usage: python tests/native-app/build.py [--arm64-only]
  (--arm64-only rebuilds the arm64 APKs only; its libraries link
  against the arm64 sysroot, out/guest/arm64, cargo xtask fetch-guest
  --arch arm64 --stage sysroot)
  needs ANDROID_HOME or %LOCALAPPDATA%\\Android\\Sdk (build-tools 34+,
  platforms/android-34+), a JDK, llvm-mingw (ANDRUNA_LLVM_MINGW, default
  C:/tools/llvm-mingw), the guest sysroot and libraries in out/ (cargo
  xtask stage-dev) and the AOSP headers (ANDRUNA_AOSP_DIR, default
  third_party/aosp, else the shared guest-dev checkout).
"""

import glob
import os
import shutil
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
SRC = HERE / "src"
JNI = HERE / "jni"
LLVM_MINGW = Path(os.environ.get("ANDRUNA_LLVM_MINGW", "C:/tools/llvm-mingw"))
GUEST = ROOT / "out" / "guest" / "x64"


def sdk():
    root = os.environ.get("ANDROID_HOME") or os.path.join(
        os.environ.get("LOCALAPPDATA", ""), "Android", "Sdk")
    tools = sorted(glob.glob(os.path.join(root, "build-tools", "*")))
    platforms = sorted(glob.glob(os.path.join(root, "platforms", "android-3[4-6]", "android.jar")))
    if not tools or not platforms:
        sys.exit("Android SDK build-tools or platforms not found")
    return tools[-1], platforms[-1]


def aosp_dir():
    d = os.environ.get("ANDRUNA_AOSP_DIR")
    if d:
        return Path(d)
    if (ROOT / "third_party" / "aosp" / "frameworks" / "native" / "opengl").is_dir():
        return ROOT / "third_party" / "aosp"
    common = subprocess.run(["git", "rev-parse", "--git-common-dir"], cwd=ROOT,
                            capture_output=True, text=True, check=True).stdout.strip()
    shared = (ROOT / common).resolve().parent / "out" / "guest-dev" / "aosp"
    if (shared / "frameworks" / "native" / "opengl").is_dir():
        return shared
    sys.exit("no AOSP headers: set ANDRUNA_AOSP_DIR")


def run(*args):
    print(" ".join(str(a) for a in args), flush=True)
    subprocess.run([str(a) for a in args], check=True, shell=str(args[0]).endswith(".bat"))


def find_lib(name):
    for d in (GUEST / "art-root" / "lib64", GUEST / "hwui" / "out",
              ROOT / "out" / "gles" / "x64" / "guest"):
        if (d / name).is_file():
            return d / name
    sys.exit(f"{name} not found in out/ (cargo xtask stage-dev)")


# The target triple and the APK's ABI directory per architecture.
ARCHES = {"x64": ("x86_64-linux-android29", "x86_64"),
          "arm64": ("aarch64-linux-android29", "arm64-v8a")}
SYSTEM_LIBS = ("liblog.so", "libandroid.so", "libEGL.so", "libGLESv2.so",
               "libmediandk.so", "libsync.so", "libamidi.so")


def build_natives(work, arch="x64"):
    """The libraries, in work/lib-<arch>."""
    aosp = aosp_dir()
    triple = ARCHES[arch][0]
    guest = ROOT / "out" / "guest" / arch
    sysroot = guest / "sysroot"
    lib = sysroot / "usr" / "lib"
    if arch == "x64":
        rt = next((LLVM_MINGW / "lib" / "clang").glob("*/lib/linux/libclang_rt.builtins-x86_64.a"))
    else:
        rt = guest / "builtins" / "libclang_rt.builtins.a"
    if not (lib / "crtbegin_so.o").is_file() or not rt.is_file():
        sys.exit(f"no {arch} guest sysroot in {guest} (cargo xtask fetch-guest --arch {arch} --stage sysroot)")
    links = work / f"links-{arch}"
    links.mkdir()
    for n in SYSTEM_LIBS:
        if arch == "x64":
            shutil.copy2(find_lib(n), links / n)
        else:
            # Link-time stand-ins with the system libraries' sonames: an
            # app links against the system's libraries by name only.
            empty = links / "empty.c"
            empty.write_text("", encoding="utf-8")
            run(LLVM_MINGW / "bin" / "clang.exe", f"--target={triple}", "-fuse-ld=lld", "-shared",
                "-nostdlib", f"-Wl,-soname,{n}", empty, "-o", links / n)
    out = work / f"lib-{arch}"
    out.mkdir()
    inc = [aosp / "libnativehelper" / "include_jni",
           aosp / "system" / "logging" / "liblog" / "include",
           aosp / "frameworks" / "native" / "include",
           aosp / "frameworks" / "native" / "libs" / "nativewindow" / "include",
           aosp / "frameworks" / "native" / "libs" / "arect" / "include",
           aosp / "frameworks" / "native" / "opengl" / "include",
           ROOT / "out" / "framework" / "deps" / "frameworks" / "av" / "media" / "ndk" / "include",
           aosp / "system" / "core" / "libsync" / "include" / "ndk",
           aosp / "frameworks" / "base" / "media" / "native" / "midi" / "include"]

    def so(name, src, libs, api="29"):
        target = triple.removesuffix("29") + api
        cmd = [LLVM_MINGW / "bin" / "clang.exe", f"--target={target}", "-fuse-ld=lld",
               "-O2", "-fPIC", "-shared", f"--sysroot={sysroot}", "-nostdlib", "-Wall", "-Werror",
               "-Wno-nullability-completeness", "-Wno-deprecated-declarations",
               "-Wl,--build-id=sha1", f"-Wl,-soname,{name}", "-Wl,-z,max-page-size=16384"]
        for i in inc:
            cmd += ["-I", i]
        cmd += [lib / "crtbegin_so.o", src, f"-L{out}", f"-L{links}", f"-L{lib}"]
        cmd += libs + ["-lc", "-ldl", rt, lib / "crtend_so.o", "-o", out / name]
        run(*cmd)

    so("libnativedep.so", JNI / "nativedep.c", [])
    so("libnativetest.so", JNI / "nativetest.c", ["-lnativedep", "-llog"])
    so("libnativeactivity.so", JNI / "nativeactivity.c", ["-landroid", "-llog", "-lEGL", "-lGLESv2"])
    so("libnativeext.so", JNI / "nativeext.c", [])
    so("libnativendk.so", JNI / "nativendk.c", ["-lmediandk", "-landroid", "-lsync", "-lamidi"],
       api="36")
    return out


def build_apk(tools, android_jar, work, natives, extract, package, out_name, abi="x86_64"):
    tool = lambda name: os.path.join(tools, name)
    w = work / out_name.replace(".apk", "")
    w.mkdir()
    manifest = w / "AndroidManifest.xml"
    manifest.write_text((SRC / "AndroidManifest.xml").read_text(encoding="utf-8")
                        .replace("${EXTRACT}", "true" if extract else "false"), encoding="utf-8")
    linked = w / "linked.apk"
    run(tool("aapt2.exe"), "link", "-o", linked, "-I", android_jar, "--manifest", manifest,
        "-A", SRC / "assets", "--rename-manifest-package", package,
        "--min-sdk-version", "26", "--target-sdk-version", "36",
        "--version-code", "1", "--version-name", "1.0")
    classes = w / "classes"
    java = glob.glob(str(SRC / "java" / "**" / "*.java"), recursive=True)
    run("javac", "--release", "11", "-classpath", android_jar, "-d", classes, *java)
    dex_out = w / "dex"
    dex_out.mkdir()
    class_files = glob.glob(str(classes / "**" / "*.class"), recursive=True)
    run(tool("d8.bat"), "--release", "--min-api", "26", "--lib", android_jar,
        "--output", dex_out, *class_files)
    with zipfile.ZipFile(linked, "a") as z:
        z.write(dex_out / "classes.dex", "classes.dex", compress_type=zipfile.ZIP_DEFLATED)
        for f in sorted(natives.iterdir()):
            z.write(f, f"lib/{abi}/{f.name}",
                    compress_type=zipfile.ZIP_DEFLATED if extract else zipfile.ZIP_STORED)
    aligned = w / "aligned.apk"
    run(tool("zipalign.exe"), "-p", "-f", "4", linked, aligned)
    ks = w / "key.p12"
    run("keytool", "-genkeypair", "-keystore", ks, "-storetype", "PKCS12",
        "-storepass", "native", "-alias", "native", "-keyalg", "EC",
        "-groupname", "secp256r1", "-dname", "CN=Andruna native test", "-validity", "36500")
    out = HERE / out_name
    run(tool("apksigner.bat"), "sign", "--ks", ks, "--ks-pass", "pass:native",
        "--v1-signing-enabled", "false", "--v2-signing-enabled", "true",
        "--v3-signing-enabled", "true", "--v4-signing-enabled", "false",
        "--min-sdk-version", "26", "--out", out, aligned)
    print(f"wrote {out} ({out.stat().st_size} bytes)")


def main():
    tools, android_jar = sdk()
    # Inside the checkout's out directory, never outside the repository.
    scratch = ROOT / "out" / "native-app"
    scratch.mkdir(parents=True, exist_ok=True)
    work = Path(tempfile.mkdtemp(prefix="build-", dir=scratch))
    try:
        if "--arm64-only" not in sys.argv[1:]:
            natives = build_natives(work)
            build_apk(tools, android_jar, work, natives, True, "org.andruna.nativeapp", "native.apk")
            build_apk(tools, android_jar, work, natives, False, "org.andruna.nativeapp.mapped",
                      "native-mapped.apk")
        arm64 = build_natives(work, "arm64")
        build_apk(tools, android_jar, work, arm64, True, "org.andruna.nativeapp.arm64",
                  "native-arm64.apk", abi="arm64-v8a")
        build_apk(tools, android_jar, work, arm64, False, "org.andruna.nativeapp.arm64.mapped",
                  "native-arm64-mapped.apk", abi="arm64-v8a")
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
