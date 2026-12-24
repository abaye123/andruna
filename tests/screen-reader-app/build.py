"""Builds screen-reader.apk from src/ with
tests/headless-activity/build.py's steps: views of every kind a screen
reader meets, a view with virtual nodes, a dialog, a view that lies about
its nodes, and buttons that hang and end the process (ADR 0269). The APK is
committed so crates/andruna-sysd/tests/screen_reader.rs needs no SDK; rerun
this script only to change the app.

usage: python tests/screen-reader-app/build.py
"""

import importlib.util
import os

HERE = os.path.dirname(os.path.abspath(__file__))


def main():
    spec = importlib.util.spec_from_file_location(
        "headless_build", os.path.join(HERE, "..", "headless-activity", "build.py"))
    b = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(b)
    b.build(os.path.join(HERE, "src"), os.path.join(HERE, "screen-reader.apk"), "screen-reader")


if __name__ == "__main__":
    main()
