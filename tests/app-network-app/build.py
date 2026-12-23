"""Builds way.apk and other.apk, the same app under two names, with
tests/headless-activity/build.py's steps (aapt2, javac, d8, zipalign,
apksigner with a key made for the run). The APKs are committed so
crates/andruna-sysd/tests/app_network.rs needs no SDK; rerun this script
only to change the app.

usage: python tests/app-network-app/build.py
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
    b.build(src, os.path.join(HERE, "way.apk"), "app-network-app")
    with tempfile.TemporaryDirectory() as t:
        other = os.path.join(t, "src")
        shutil.copytree(src, other)
        shutil.copy(os.path.join(HERE, "other", "AndroidManifest.xml"), other)
        b.build(other, os.path.join(HERE, "other.apk"), "app-network-other")


if __name__ == "__main__":
    main()
