"""Builds site.apk from site/ and caller.apk from caller/ with
tests/headless-activity/build.py's steps (aapt2, javac, d8, zipalign,
apksigner with a key made for the run). The APKs are committed so
crates/andruna-sysd/tests/site_links.rs needs no SDK; rerun this script
only to change the apps.

usage: python tests/site-app/build.py
"""

import importlib.util
import os

HERE = os.path.dirname(os.path.abspath(__file__))


def main():
    spec = importlib.util.spec_from_file_location(
        "headless_build", os.path.join(HERE, "..", "headless-activity", "build.py"))
    b = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(b)
    for name in ("site", "caller"):
        b.build(os.path.join(HERE, name), os.path.join(HERE, name + ".apk"), "site-app")


if __name__ == "__main__":
    main()
