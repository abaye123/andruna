"""Builds tasks.apk from src/ and other.apk (a second app, which the
first one opens) from other/src/ with tests/headless-activity/build.py's steps
(aapt2, javac, d8, zipalign, apksigner with a key made for the run). The
APKs are committed so crates/andruna-sysd/tests/tasks.rs needs no
SDK; rerun this script only to change the apps.

usage: python tests/tasks-app/build.py
"""

import importlib.util
import os

HERE = os.path.dirname(os.path.abspath(__file__))


def main():
    spec = importlib.util.spec_from_file_location(
        "headless_build", os.path.join(HERE, "..", "headless-activity", "build.py"))
    b = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(b)
    b.build(os.path.join(HERE, "src"), os.path.join(HERE, "tasks.apk"), "tasks-app")
    b.build(os.path.join(HERE, "other", "src"), os.path.join(HERE, "other.apk"), "tasks-app")


if __name__ == "__main__":
    main()
