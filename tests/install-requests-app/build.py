"""Builds the apps of crates/andruna-sysd/tests/app_installs.rs (ADR 0211)
with tests/headless-activity/build.py's tools: target-1.apk, target-2.apk
and target-3.apk (org.andruna.installtarget, version codes 1 to 3, one
signing key), target-2-extra.apk (a split of version 2), extra-1.apk
(org.andruna.installextra, installed together with the target), and
requester.apk (org.andruna.installs), which carries them as assets and
asks Andruna to install them; old-requester.apk
(org.andruna.oldinstalls) is the same code for API 25 without
REQUEST_INSTALL_PACKAGES, as apps written before Android 8. The APKs are committed so
the test needs no SDK; rerun this script only to change the apps.

usage: python tests/install-requests-app/build.py
"""

import glob
import importlib.util
import os
import shutil
import sys
import tempfile
import zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))

import apk_sources  # noqa: E402 (tests/apk_sources.py)


def headless():
    spec = importlib.util.spec_from_file_location(
        "headless_build", os.path.join(HERE, "..", "headless-activity", "build.py"))
    b = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(b)
    return b


def build(b, src, out, version_code, ks, work, assets=(), manifest=None, target_sdk=36,
          code=True):
    """Builds `out` from `src` with `version_code`, signed with `ks`;
    `assets` lists (name, file) pairs stored uncompressed below assets/;
    `manifest` replaces src/AndroidManifest.xml; without `code`, no dex."""
    tools, android_jar = b.sdk()
    tool = lambda name: os.path.join(tools, name)
    w = tempfile.mkdtemp(prefix="apk-", dir=work)
    linked = os.path.join(w, "linked.apk")
    b.run(tool("aapt2.exe"), "link", "-o", linked, "-I", android_jar,
          "--manifest", manifest or os.path.join(src, "AndroidManifest.xml"),
          "--min-sdk-version", str(min(26, target_sdk)),
          "--target-sdk-version", str(target_sdk),
          "--version-code", str(version_code), "--version-name", f"{version_code}.0")
    dex_out = os.path.join(w, "dex")
    os.makedirs(dex_out)
    if code:
        classes = os.path.join(w, "classes")
        java = glob.glob(os.path.join(src, "java", "**", "*.java"), recursive=True)
        b.run("javac", "--release", "11", "-classpath", android_jar, "-d", classes, *java)
        class_files = glob.glob(os.path.join(classes, "**", "*.class"), recursive=True)
        b.run(tool("d8.bat"), "--release", "--min-api", "26", "--lib", android_jar,
              "--output", dex_out, *class_files)
    with zipfile.ZipFile(linked, "a", zipfile.ZIP_DEFLATED) as z:
        if code:
            z.write(os.path.join(dex_out, "classes.dex"), "classes.dex")
        source = apk_sources.describe(os.path.dirname(manifest) if manifest else src)
        if source:
            z.writestr(apk_sources.ENTRY, source)
        for name, path in assets:
            # Stored: the provider opens them as file descriptors.
            z.write(path, "assets/" + name, compress_type=zipfile.ZIP_STORED)
    aligned = os.path.join(w, "aligned.apk")
    b.run(tool("zipalign.exe"), "-p", "-f", "4", linked, aligned)
    b.run(tool("apksigner.bat"), "sign", "--ks", ks, "--ks-pass", "pass:installs",
          "--v1-signing-enabled", "false", "--v2-signing-enabled", "true",
          "--v3-signing-enabled", "true", "--v4-signing-enabled", "false",
          "--min-sdk-version", "26", "--out", out, aligned)
    print(f"wrote {out} ({os.path.getsize(out)} bytes)")


def main():
    b = headless()
    # Inside the checkout's out directory, never outside the repository.
    scratch = os.path.join(HERE, "..", "..", "out", "install-requests-app")
    os.makedirs(scratch, exist_ok=True)
    work = tempfile.mkdtemp(prefix="build-", dir=scratch)
    try:
        ks = os.path.join(work, "key.p12")
        b.run("keytool", "-genkeypair", "-keystore", ks, "-storetype", "PKCS12",
              "-storepass", "installs", "-alias", "installs", "-keyalg", "EC",
              "-groupname", "secp256r1", "-dname", "CN=Andruna install test",
              "-validity", "36500")
        targets = []
        for code in (1, 2, 3):
            out = os.path.join(HERE, f"target-{code}.apk")
            build(b, os.path.join(HERE, "target"), out, code, ks, work)
            targets.append((f"target-{code}.apk", out))
        for name, src, version, code in (("target-2-extra.apk", "target-split", 2, False),
                                         ("extra-1.apk", "extra", 1, True)):
            out = os.path.join(HERE, name)
            build(b, os.path.join(HERE, "target"), out, version, ks, work, code=code,
                  manifest=os.path.join(HERE, src, "AndroidManifest.xml"))
            targets.append((name, out))
        build(b, os.path.join(HERE, "requester"), os.path.join(HERE, "requester.apk"), 1, ks,
              work, targets)
        build(b, os.path.join(HERE, "requester"), os.path.join(HERE, "old-requester.apk"), 1,
              ks, work, targets,
              manifest=os.path.join(HERE, "old-requester", "AndroidManifest.xml"),
              target_sdk=25)
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
