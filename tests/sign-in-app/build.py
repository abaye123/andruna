"""Builds the three APKs of the saved passwords test from src/ with
tests/headless-activity/build.py's steps (aapt2, javac, d8, zipalign,
apksigner with a key made for each build, so no two have the same one):
signin.apk, resigned.apk (the same app signed by someone else) and
other.apk (the same form in the package org.andruna.signin.other). They are
committed so crates/andruna-sysd/tests/passwords.rs needs no SDK; rerun
this script only to change the app.

usage: python tests/sign-in-app/build.py
"""

import importlib.util
import os
import shutil

HERE = os.path.dirname(os.path.abspath(__file__))


def main():
    spec = importlib.util.spec_from_file_location(
        "headless_build", os.path.join(HERE, "..", "headless-activity", "build.py"))
    b = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(b)
    src = os.path.join(HERE, "src")
    for name in ("signin", "resigned"):
        b.build(src, os.path.join(HERE, name + ".apk"), "sign-in-app")
    other = os.path.join(HERE, "..", "..", "out", "sign-in-app", "other-src")
    shutil.rmtree(other, ignore_errors=True)
    shutil.copytree(src, other)
    manifest = os.path.join(other, "AndroidManifest.xml")
    with open(manifest, encoding="utf-8") as f:
        text = f.read()
    with open(manifest, "w", encoding="utf-8", newline="\n") as f:
        f.write(text.replace('package="org.andruna.signin"', 'package="org.andruna.signin.other"'))
    b.build(other, os.path.join(HERE, "other.apk"), "sign-in-app")


if __name__ == "__main__":
    main()
