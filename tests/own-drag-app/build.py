"""Builds owndrag.apk from src/ with tests/headless-activity/build.py's steps
(aapt2, javac, d8, zipalign, apksigner with a key made for the run). The app
drags things inside its own windows (ADR 0262). The APK is committed so
crates/andruna-sysd/tests/own_drag.rs needs no SDK; rerun this script only to
change the app.

usage: python tests/own-drag-app/build.py
"""

import importlib.util
import os

HERE = os.path.dirname(os.path.abspath(__file__))


def main():
    spec = importlib.util.spec_from_file_location(
        "headless_build", os.path.join(HERE, "..", "headless-activity", "build.py"))
    b = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(b)
    b.build(os.path.join(HERE, "src"), os.path.join(HERE, "owndrag.apk"), "own-drag-app")


if __name__ == "__main__":
    main()
