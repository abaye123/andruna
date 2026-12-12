"""Builds headless.apk from src/ with the Android SDK's own tools: aapt2
links the manifest, javac and d8 build classes.dex, zipalign aligns, and
apksigner signs (schemes v2 and v3) with a key generated for this run (the
key is not kept). The APK is committed so the headless activity test
(crates/andruna-sysd/tests/headless.rs) needs no SDK; rerun this script
only to change the app.

usage: python tests/headless-activity/build.py
       (needs ANDROID_HOME or %LOCALAPPDATA%\\Android\\Sdk with build-tools
       34+ and platforms/android-34+, and a JDK)
"""

import glob
import os
import shutil
import subprocess
import sys
import tempfile
import zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))

import apk_sources  # noqa: E402 (tests/apk_sources.py)

SRC = os.path.join(HERE, "src")


def sdk():
    root = os.environ.get("ANDROID_HOME") or os.path.join(
        os.environ.get("LOCALAPPDATA", ""), "Android", "Sdk")
    tools = sorted(glob.glob(os.path.join(root, "build-tools", "*")))
    platforms = sorted(glob.glob(os.path.join(root, "platforms", "android-3[4-6]", "android.jar")))
    if not tools or not platforms:
        sys.exit("Android SDK build-tools or platforms not found")
    return tools[-1], platforms[-1]


def run(*args):
    print(" ".join(str(a) for a in args))
    subprocess.run([str(a) for a in args], check=True, shell=str(args[0]).endswith(".bat"))


def build(src, out, name, extra=(), link_args=()):
    """Builds `out` from `src` (AndroidManifest.xml, java/, and res/ when it
    exists, whose R class is compiled with the sources); also used by
    tests/notification-app/build.py. `extra` lists (path in the APK, file)
    pairs added uncompressed, for example native libraries and assets.
    `link_args` are added to aapt2 link, for example
    --rename-manifest-package."""
    tools, android_jar = sdk()
    tool = lambda name: os.path.join(tools, name)
    # Inside the checkout's out directory, never outside the repository.
    scratch = os.path.join(HERE, "..", "..", "out", name)
    os.makedirs(scratch, exist_ok=True)
    work = tempfile.mkdtemp(prefix="build-", dir=scratch)
    try:
        linked = os.path.join(work, "linked.apk")
        res = os.path.join(src, "res")
        link_res = []
        gen = os.path.join(work, "gen")
        if os.path.isdir(res):
            compiled = os.path.join(work, "res.zip")
            run(tool("aapt2.exe"), "compile", "--dir", res, "-o", compiled)
            link_res = ["--java", gen, compiled]
        run(tool("aapt2.exe"), "link", "-o", linked, "-I", android_jar,
            "--manifest", os.path.join(src, "AndroidManifest.xml"),
            "--min-sdk-version", "26", "--target-sdk-version", "36",
            "--version-code", "1", "--version-name", "1.0", *link_args, *link_res)
        classes = os.path.join(work, "classes")
        java = glob.glob(os.path.join(src, "java", "**", "*.java"), recursive=True)
        java += glob.glob(os.path.join(gen, "**", "*.java"), recursive=True)
        run("javac", "--release", "11", "-classpath", android_jar, "-d", classes, *java)
        dex_out = os.path.join(work, "dex")
        os.makedirs(dex_out)
        class_files = glob.glob(os.path.join(classes, "**", "*.class"), recursive=True)
        run(tool("d8.bat"), "--release", "--min-api", "26", "--lib", android_jar,
            "--output", dex_out, *class_files)
        with zipfile.ZipFile(linked, "a", zipfile.ZIP_DEFLATED) as z:
            z.write(os.path.join(dex_out, "classes.dex"), "classes.dex")
            source = apk_sources.describe(src)
            if source:
                z.writestr(apk_sources.ENTRY, source)
            for arcname, path in extra:
                # Stored, as Android wants native libraries and assets that
                # are opened as file descriptors (AssetManager.openFd).
                z.write(path, arcname, compress_type=zipfile.ZIP_STORED)
        aligned = os.path.join(work, "aligned.apk")
        run(tool("zipalign.exe"), "-p", "-f", "4", linked, aligned)
        ks = os.path.join(work, "key.p12")
        run("keytool", "-genkeypair", "-keystore", ks, "-storetype", "PKCS12",
            "-storepass", "headless", "-alias", "headless", "-keyalg", "EC",
            "-groupname", "secp256r1", "-dname", "CN=Andruna headless test", "-validity", "36500")
        run(tool("apksigner.bat"), "sign", "--ks", ks, "--ks-pass", "pass:headless",
            "--v1-signing-enabled", "false", "--v2-signing-enabled", "true",
            "--v3-signing-enabled", "true", "--v4-signing-enabled", "false",
            "--min-sdk-version", "26", "--out", out, aligned)
        print(f"wrote {out} ({os.path.getsize(out)} bytes)")
    finally:
        shutil.rmtree(work, ignore_errors=True)


def main():
    build(SRC, os.path.join(HERE, "headless.apk"), "headless-activity")


if __name__ == "__main__":
    main()
