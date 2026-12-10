"""Builds exits.apk, watcher.apk and faults.apk from their directories with
tests/headless-activity/build.py's steps (aapt2, javac, d8, zipalign,
apksigner with a key made for the run). The APKs are committed so
crates/andruna-sysd/tests/exit_records.rs needs no SDK; rerun this script
only to change the apps.

usage: python tests/exit-app/build.py
"""

import importlib.util
import os

HERE = os.path.dirname(os.path.abspath(__file__))


def main():
    spec = importlib.util.spec_from_file_location(
        "headless_build", os.path.join(HERE, "..", "headless-activity", "build.py"))
    b = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(b)
    for name in ("exits", "watcher", "faults"):
        b.build(os.path.join(HERE, name), os.path.join(HERE, f"{name}.apk"), f"exit-{name}")


if __name__ == "__main__":
    main()
