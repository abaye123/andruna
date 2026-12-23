"""Builds owner.apk and viewer.apk from owner/ and viewer/ with
tests/headless-activity/build.py's steps (aapt2, javac, d8, zipalign,
apksigner with a key made for the run, so the two have different signers).
The APKs are committed so crates/andruna-sysd/tests/shared_media_app.rs needs no
SDK; rerun this script only to change the apps.

usage: python tests/shared-media-app/build.py
"""

import importlib.util
import os

HERE = os.path.dirname(os.path.abspath(__file__))


def main():
    spec = importlib.util.spec_from_file_location(
        "headless_build", os.path.join(HERE, "..", "headless-activity", "build.py"))
    b = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(b)
    for name in ("owner", "viewer"):
        b.build(os.path.join(HERE, name), os.path.join(HERE, f"{name}.apk"),
                f"shared-media-{name}")


if __name__ == "__main__":
    main()
