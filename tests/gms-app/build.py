"""Builds gms.apk from src/ with tests/headless-activity/build.py's steps
(aapt2, javac, d8, zipalign, apksigner with a key made for the run), and
gms-second.apk, the same app as org.andruna.gms.second, which asks only for
the location. The APKs are committed so
crates/andruna-sysd/tests/microg_app.rs needs no SDK; rerun this script only
to change the app.

usage: python tests/gms-app/build.py
"""

import importlib.util
import os

HERE = os.path.dirname(os.path.abspath(__file__))


def main():
    spec = importlib.util.spec_from_file_location(
        "headless_build", os.path.join(HERE, "..", "headless-activity", "build.py"))
    b = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(b)
    b.build(os.path.join(HERE, "src"), os.path.join(HERE, "gms.apk"), "gms-app")
    b.build(os.path.join(HERE, "src"), os.path.join(HERE, "gms-second.apk"), "gms-app",
            link_args=["--rename-manifest-package", "org.andruna.gms.second"])


if __name__ == "__main__":
    main()
