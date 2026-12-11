"""Builds process-service.apk, process-client.apk, process-slow.apk and
process-player.apk from service/, client/, slow/ and player/ with tests/headless-activity/build.py's steps
(aapt2, javac, d8, zipalign, apksigner with a key made for the run). The
APKs are committed so crates/andruna-sysd/tests/app_processes.rs and
process_states.rs need no SDK; rerun this script only to change the apps.

usage: python tests/process-app/build.py
"""

import importlib.util
import os

HERE = os.path.dirname(os.path.abspath(__file__))


def main():
    spec = importlib.util.spec_from_file_location(
        "headless_build", os.path.join(HERE, "..", "headless-activity", "build.py"))
    b = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(b)
    for name in ("service", "client", "slow", "player"):
        b.build(os.path.join(HERE, name), os.path.join(HERE, f"process-{name}.apk"),
                f"process-{name}")


if __name__ == "__main__":
    main()
