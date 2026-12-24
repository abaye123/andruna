"""Builds media_metadata.apk from src/ with tests/headless-activity/build.py's
steps (aapt2, javac, d8, zipalign, apksigner with a key made for the run),
with three assets stored uncompressed:

  clip.mp4   the clip of tests/media-codec-app (`cargo run -p andruna-media
             --bin andruna-audio -- clip <path>`: Windows' own H.264 and AAC
             encoders, ADR 0150), with texts and a cover added
  song.mp3   an ID3 tag with texts and a cover, and silence
  cover.png  that cover

All of their content is Andruna's own. The APK is committed so
crates/andruna-sysd/tests/media_metadata_app.rs needs no SDK; rerun this
script only to change the app.

usage: python tests/media-metadata-app/build.py
"""

import importlib.util
import os
import struct
import subprocess
import tempfile
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.normpath(os.path.join(HERE, "..", ".."))


def cover():
    """A PNG of 16x16 blue pixels."""
    def chunk(kind, data):
        return (struct.pack(">I", len(data)) + kind + data
                + struct.pack(">I", zlib.crc32(kind + data)))
    rows = b"".join(b"\0" + bytes((0, 0, 255)) * 16 for _ in range(16))
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 16, 16, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(rows, 9)) + chunk(b"IEND", b""))


def box(kind, data):
    return struct.pack(">I", len(data) + 8) + kind + data


def tagged(clip, picture):
    """The clip with iTunes' texts and cover in its `moov` box, which Windows
    writes last, so nothing else in the file moves."""
    at = 0
    while clip[at + 4:at + 8] != b"moov":
        at += struct.unpack(">I", clip[at:at + 4])[0]
    size = struct.unpack(">I", clip[at:at + 4])[0]
    assert at + size == len(clip), "the moov box is not the last one"

    def item(name, kind, data):
        return box(name, box(b"data", struct.pack(">II", kind, 0) + data))
    text = lambda name, s: item(name, 1, s.encode("utf-8"))
    items = (text(b"\xa9nam", "Caf\u00e9 clip") + text(b"\xa9ART", "The artist")
             + text(b"\xa9alb", "The album") + text(b"aART", "The band")
             + text(b"\xa9wrt", "The composer") + text(b"\xa9gen", "Test")
             + text(b"\xa9day", "2026")
             + item(b"trkn", 0, struct.pack(">4H", 0, 3, 12, 0))
             + item(b"disk", 0, struct.pack(">3H", 0, 1, 2))
             + item(b"covr", 14, picture))
    hdlr = box(b"hdlr", struct.pack(">II4s4s", 0, 0, b"mdir", b"appl") + bytes(9))
    udta = box(b"udta", box(b"meta", bytes(4) + hdlr + box(b"ilst", items)))
    return clip[:at] + struct.pack(">I", size + len(udta)) + clip[at + 4:] + udta


def song(picture):
    """An MP3 file: ID3v2.3, then 100 frames of silence (MPEG-1 layer III,
    128 kbit/s, 44.1 kHz, stereo: 417 bytes and 1152 samples each)."""
    def frame(kind, data):
        return kind + struct.pack(">IH", len(data), 0) + data
    # Encoding 1: UTF-16 with a byte order mark.
    text = lambda kind, s: frame(kind, b"\1" + s.encode("utf-16"))
    tag = (text(b"TIT2", "Caf\u00e9 song") + text(b"TPE1", "The singer")
           + text(b"TALB", "The record") + text(b"TPE2", "The choir")
           + text(b"TCON", "(17)") + text(b"TRCK", "7/9") + text(b"TYER", "2025")
           + frame(b"APIC", b"\0image/png\0\3\0" + picture))
    size = bytes((len(tag) >> s) & 0x7F for s in (21, 14, 7, 0))
    return b"ID3\3\0\0" + size + tag + (b"\xff\xfb\x90\x00" + bytes(413)) * 100


def main():
    spec = importlib.util.spec_from_file_location(
        "headless_build", os.path.join(HERE, "..", "headless-activity", "build.py"))
    b = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(b)
    scratch = os.path.join(ROOT, "out", "media-metadata-app")
    os.makedirs(scratch, exist_ok=True)
    work = tempfile.mkdtemp(prefix="clip-", dir=scratch)
    clip = os.path.join(work, "clip.mp4")
    subprocess.run(["cargo", "run", "-q", "-p", "andruna-media", "--bin", "andruna-audio", "--",
                    "clip", clip, "--width", "160", "--height", "120", "--fps", "30",
                    "--frames", "30", "--hz", "1000"], cwd=ROOT, check=True)
    with open(clip, "rb") as f:
        plain = f.read()
    picture = cover()
    extra = []
    for name, data in (("clip.mp4", tagged(plain, picture)), ("song.mp3", song(picture)),
                       ("cover.png", picture)):
        path = os.path.join(work, name)
        with open(path, "wb") as f:
            f.write(data)
        extra.append((f"assets/{name}", path))
    b.build(os.path.join(HERE, "src"), os.path.join(HERE, "media_metadata.apk"),
            "media-metadata-app", extra=extra)


if __name__ == "__main__":
    main()
