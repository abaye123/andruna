"""Builds the apps of crates/andruna-sysd/tests/recognizer_app.rs with
tests/headless-activity/build.py's steps: recognizer.apk, a speech recogniser
that answers with a fixed text and never opens a microphone (ADR 0285);
second.apk, the same under another package name; and client.apk, an app that
wants speech recognised. The APKs are committed so the test needs no SDK;
rerun this script only to change the apps.

usage: python tests/recognizer-app/build.py
"""

import importlib.util
import os

HERE = os.path.dirname(os.path.abspath(__file__))


def main():
    spec = importlib.util.spec_from_file_location(
        "headless_build", os.path.join(HERE, "..", "headless-activity", "build.py"))
    b = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(b)
    for src, name, package in (("recognizer", "recognizer", None),
                               ("recognizer", "second", "org.andruna.recognizer.second"),
                               ("client", "client", None)):
        rename = ("--rename-manifest-package", package) if package else ()
        b.build(os.path.join(HERE, src), os.path.join(HERE, f"{name}.apk"),
                f"recognizer-{name}", link_args=rename)


if __name__ == "__main__":
    main()
