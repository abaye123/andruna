"""Builds left_open.apk from src/ with tests/headless-activity/build.py's steps
(aapt2, javac, d8, zipalign, apksigner with a key made for the run), with
assets/clip.mp4 stored uncompressed: the clip of tests/media-codec-app, made
with Windows' own encoders (ADR 0150). The app plays its pictures only.
The APK is committed so crates/andruna-sysd/tests/left_open_app.rs needs no
SDK; rerun this script only to change the app.

usage: python tests/left-open-app/build.py
"""

import importlib.util
import os
import subprocess
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.normpath(os.path.join(HERE, "..", ".."))


def main():
    spec = importlib.util.spec_from_file_location(
        "headless_build", os.path.join(HERE, "..", "headless-activity", "build.py"))
    b = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(b)
    scratch = os.path.join(ROOT, "out", "left-open-app")
    os.makedirs(scratch, exist_ok=True)
    clip = os.path.join(tempfile.mkdtemp(prefix="clip-", dir=scratch), "clip.mp4")
    subprocess.run(["cargo", "run", "-q", "-p", "andruna-media", "--bin", "andruna-audio", "--",
                    "clip", clip, "--width", "160", "--height", "120", "--fps", "30",
                    "--frames", "30", "--hz", "1000"], cwd=ROOT, check=True)
    b.build(os.path.join(HERE, "src"), os.path.join(HERE, "left_open.apk"), "left-open-app",
            extra=[("assets/clip.mp4", clip)])


if __name__ == "__main__":
    main()
