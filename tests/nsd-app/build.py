"""Builds nsd.apk from src/ with tests/headless-activity/build.py's steps
(aapt2, javac, d8, zipalign, apksigner with a key made for the run), and
nsd-peer.apk, the same app as org.andruna.nsd.peer, which discovers and
resolves what the first registers. The APKs are committed so
crates/andruna-sysd/tests/nsd_app.rs needs no SDK; rerun this script only
to change the app.

usage: python tests/nsd-app/build.py
"""

import importlib.util
import os

HERE = os.path.dirname(os.path.abspath(__file__))


def main():
    spec = importlib.util.spec_from_file_location(
        "headless_build", os.path.join(HERE, "..", "headless-activity", "build.py"))
    b = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(b)
    b.build(os.path.join(HERE, "src"), os.path.join(HERE, "nsd.apk"), "nsd-app")
    b.build(os.path.join(HERE, "src"), os.path.join(HERE, "nsd-peer.apk"), "nsd-app",
            link_args=["--rename-manifest-package", "org.andruna.nsd.peer"])


if __name__ == "__main__":
    main()
