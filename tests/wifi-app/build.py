"""Builds lamp.apk and old.apk, the same app for API 36 and for API 28,
with tests/headless-activity/build.py's steps (aapt2, javac, d8, zipalign,
apksigner with a key made for the run). The APKs are committed so
crates/andruna-sysd/tests/wifi_app.rs needs no SDK; rerun this script only
to change the app.

usage: python tests/wifi-app/build.py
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
    b.build(src, os.path.join(HERE, "lamp.apk"), "wifi-app")
    with tempfile.TemporaryDirectory() as t:
        old = os.path.join(t, "src")
        shutil.copytree(src, old)
        shutil.copy(os.path.join(HERE, "old", "AndroidManifest.xml"), old)
        b.build(old, os.path.join(HERE, "old.apk"), "wifi-old")


if __name__ == "__main__":
    main()
