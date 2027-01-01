"""Builds old.apk and current.apk, the same app for API 28 and for API 37,
with tests/headless-activity/build.py's steps (aapt2, javac, d8, zipalign,
apksigner with a key made for the run). The APKs are committed so
crates/andruna-sysd/tests/target_sdk.rs needs no SDK; rerun this script only
to change the app.

usage: python tests/target-sdk-app/build.py
"""

import importlib.util
import os
import shutil
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))


def main():
    spec = importlib.util.spec_from_file_location(
        "headless_build", os.path.join(HERE, "..", "headless-activity", "build.py"))
    b = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(b)
    src = os.path.join(HERE, "src")
    b.build(src, os.path.join(HERE, "old.apk"), "target-sdk-old")
    with tempfile.TemporaryDirectory() as t:
        copy = os.path.join(t, "src")
        shutil.copytree(src, copy)
        shutil.copy(os.path.join(HERE, "new", "AndroidManifest.xml"), copy)
        b.build(copy, os.path.join(HERE, "current.apk"), "target-sdk-current")


if __name__ == "__main__":
    main()
