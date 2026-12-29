"""Builds window.apk from src/ with the Android SDK's own tools: aapt2
links the manifest, javac and d8 build classes.dex, zipalign aligns, and
apksigner signs (schemes v2 and v3) with a key generated for this run (the
key is not kept). The APK is committed so the window activity test
(crates/andruna-sysd/tests/window_activity.rs) needs no SDK; rerun this script
only to change the app.

APKs from the same source: window.apk (org.andruna.window, relaunched
on a size change) and window_cc.apk (org.andruna.window.cc, whose manifest
declares the size and layout configChanges: onConfigurationChanged),
window_dialog.apk (org.andruna.window.dialog, which shows an AlertDialog
over the activity after its first draw), window_software.apk
(org.andruna.window.software: the activity in a window drawn on the CPU),
window_handover.apk (org.andruna.window.handover: a CPU-drawn activity
and two drawn by HWUI in turn in one task window),
window_surfaces.apk (org.andruna.window.surfaces: SurfacesActivity, a
SurfaceView drawn with lockCanvas and a software layer), window_gl.apk
(org.andruna.window.gl: the same with a GLSurfaceView),
window_software_gl.apk (org.andruna.window.softwaregl: the same in a
window drawn on the CPU) and
window_texture.apk (org.andruna.window.texture: the same with a
TextureView), and window_glbench.apk (org.andruna.window.glbench:
GlBenchActivity, a GL thread drawing continuously beside HWUI, for the
frame time measurement in crates/andruna-sysd/tests/native_graphics.rs;
window_glbench_solo.apk the same with the view drawn once),
window_caption.apk (org.andruna.window.caption, target SDK 34: sets its
status bar color after the first draw and on each tap, ADR 0166),
window_orientation.apk (org.andruna.window.orientation:
OrientationActivity, which asks for an orientation on a key) and
window_textures.apk (org.andruna.window.textures: TexturesActivity, a
grid of TextureViews drawn once, for
crates/andruna-sysd/tests/texture_frames.rs).

usage: python tests/window-activity/build.py [window_caption.apk ...]
       (names: build only those APKs)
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


def main():
    only = set(sys.argv[1:])
    for manifest, apk, *target in (("AndroidManifest.xml", "window.apk"),
                          ("AndroidManifest-configchanges.xml", "window_cc.apk"),
                          ("AndroidManifest-dialog.xml", "window_dialog.apk"),
                          ("AndroidManifest-software.xml", "window_software.apk"),
                          ("AndroidManifest-handover.xml", "window_handover.apk"),
                          ("AndroidManifest-surfaces.xml", "window_surfaces.apk"),
                          ("AndroidManifest-gl.xml", "window_gl.apk"),
                          ("AndroidManifest-software-gl.xml", "window_software_gl.apk"),
                          ("AndroidManifest-texture.xml", "window_texture.apk"),
                          ("AndroidManifest-glbench.xml", "window_glbench.apk"),
                          ("AndroidManifest-glbench-solo.xml", "window_glbench_solo.apk"),
                          ("AndroidManifest-caption.xml", "window_caption.apk", "34"),
                          ("AndroidManifest-orientation.xml", "window_orientation.apk"),
                          ("AndroidManifest-textures.xml", "window_textures.apk")):
        if only and apk not in only:
            continue
        build(os.path.join(SRC, manifest), os.path.join(HERE, apk), *target)


def build(manifest, out, target_sdk="36"):
    tools, android_jar = sdk()
    tool = lambda name: os.path.join(tools, name)
    # Inside the checkout's out directory, never outside the repository.
    scratch = os.path.join(HERE, "..", "..", "out", "window-activity")
    os.makedirs(scratch, exist_ok=True)
    work = tempfile.mkdtemp(prefix="build-", dir=scratch)
    try:
        linked = os.path.join(work, "linked.apk")
        run(tool("aapt2.exe"), "link", "-o", linked, "-I", android_jar,
            "--manifest", manifest,
            "--min-sdk-version", "26", "--target-sdk-version", target_sdk,
            "--version-code", "1", "--version-name", "1.0")
        classes = os.path.join(work, "classes")
        java = glob.glob(os.path.join(SRC, "java", "**", "*.java"), recursive=True)
        run("javac", "--release", "11", "-classpath", android_jar, "-d", classes, *java)
        dex_out = os.path.join(work, "dex")
        os.makedirs(dex_out)
        class_files = glob.glob(os.path.join(classes, "**", "*.class"), recursive=True)
        run(tool("d8.bat"), "--release", "--min-api", "26", "--lib", android_jar,
            "--output", dex_out, *class_files)
        with zipfile.ZipFile(linked, "a", zipfile.ZIP_DEFLATED) as z:
            z.write(os.path.join(dex_out, "classes.dex"), "classes.dex")
        aligned = os.path.join(work, "aligned.apk")
        run(tool("zipalign.exe"), "-p", "-f", "4", linked, aligned)
        ks = os.path.join(work, "key.p12")
        run("keytool", "-genkeypair", "-keystore", ks, "-storetype", "PKCS12",
            "-storepass", "window", "-alias", "window", "-keyalg", "EC",
            "-groupname", "secp256r1", "-dname", "CN=Andruna window test", "-validity", "36500")
        run(tool("apksigner.bat"), "sign", "--ks", ks, "--ks-pass", "pass:window",
            "--v1-signing-enabled", "false", "--v2-signing-enabled", "true",
            "--v3-signing-enabled", "true", "--v4-signing-enabled", "false",
            "--min-sdk-version", "26", "--out", out, aligned)
        print(f"wrote {out} ({os.path.getsize(out)} bytes)")
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
