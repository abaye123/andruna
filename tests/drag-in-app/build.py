"""Builds target.apk and other.apk from target/ and other/ with
tests/headless-activity/build.py's steps. target takes drags from Windows
(ADR 0241); other targets an Android older than drags between apps, and
tries an address target was given. The APKs are committed so
crates/andruna-sysd/tests/drag_in.rs needs no SDK; rerun this script only to
change the apps.

usage: python tests/drag-in-app/build.py
"""

import importlib.util
import os

HERE = os.path.dirname(os.path.abspath(__file__))


def main():
    spec = importlib.util.spec_from_file_location(
        "headless_build", os.path.join(HERE, "..", "headless-activity", "build.py"))
    b = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(b)
    b.build(os.path.join(HERE, "target"), os.path.join(HERE, "target.apk"), "drag-in-target")
    # aapt2 keeps a manifest's own uses-sdk.
    b.build(os.path.join(HERE, "other"), os.path.join(HERE, "other.apk"), "drag-in-other")


if __name__ == "__main__":
    main()
