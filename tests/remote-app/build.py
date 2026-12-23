"""Builds remote.apk and remote-other.apk from app/ and other/ with
tests/headless-activity/build.py's steps (aapt2, javac, d8, zipalign,
apksigner with a key made for the run). The APKs are committed so
crates/andruna-sysd/tests/remote_processes.rs needs no SDK; rerun this
script only to change the apps.

usage: python tests/remote-app/build.py
"""

import importlib.util
import os

HERE = os.path.dirname(os.path.abspath(__file__))


def main():
    spec = importlib.util.spec_from_file_location(
        "headless_build", os.path.join(HERE, "..", "headless-activity", "build.py"))
    b = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(b)
    b.build(os.path.join(HERE, "app"), os.path.join(HERE, "remote.apk"), "remote-app")
    b.build(os.path.join(HERE, "other"), os.path.join(HERE, "remote-other.apk"), "remote-other")


if __name__ == "__main__":
    main()
