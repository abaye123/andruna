"""Builds contacts.apk from src/ with tests/headless-activity/build.py's steps
(aapt2, javac, d8, zipalign, apksigner with a key made for the run). The APK
is committed so crates/andruna-sysd/tests/contacts_app.rs needs no SDK.
Rerun this script only to change the app.

usage: python tests/contacts-app/build.py
"""

import importlib.util
import os

HERE = os.path.dirname(os.path.abspath(__file__))


def main():
    spec = importlib.util.spec_from_file_location(
        "headless_build", os.path.join(HERE, "..", "headless-activity", "build.py"))
    b = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(b)
    b.build(os.path.join(HERE, "src"), os.path.join(HERE, "contacts.apk"), "contacts-app")


if __name__ == "__main__":
    main()
