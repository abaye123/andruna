"""Makes the media files of the tests with FFmpeg (a development tool, not
shipped; the files are committed so the tests need no FFmpeg).

The sound files of tests/decode.rs: 0.5 s of 1000 Hz at 48 kHz,
mono, in each compressed format.

The pictures of tests/video.rs: raw frames in IVF files, and in
video.txt what FFmpeg decodes from them: size, frames, and the FNV-1a hash
of the pictures as 8-bit NV12.

usage: python crates/andruna-media/tests/data/make.py
"""

import os
import subprocess

HERE = os.path.dirname(os.path.abspath(__file__))
FORMATS = {
    "mp3": ["-c:a", "libmp3lame", "-b:a", "64k"],
    "m4a": ["-c:a", "aac", "-b:a", "64k"],
    "aac": ["-c:a", "aac", "-b:a", "64k", "-f", "adts"],
    "ogg": ["-c:a", "libvorbis", "-q:a", "2"],
    "opus": ["-c:a", "libopus", "-b:a", "48k"],
    "flac": ["-c:a", "flac"],
}

for ext, args in FORMATS.items():
    subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi",
                    "-i", "sine=frequency=1000:sample_rate=48000:duration=0.5",
                    "-af", "volume=0.3", "-ac", "1"] + args
                   + [os.path.join(HERE, f"tone.{ext}")], check=True)


def run(*args):
    return subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", *args],
                          check=True, stdout=subprocess.PIPE).stdout


def fnv1a(data):
    h = 0xCBF29CE484222325
    for b in data:
        h = (h ^ b) * 0x100000001B3 & 0xFFFFFFFFFFFFFFFF
    return h


def nv12(i420, w, h, ten_bits):
    """Tightly packed I420 frames as the decoder gives them: even rows and columns."""
    if ten_bits:
        i420 = bytes((i420[i] | i420[i + 1] << 8) >> 2 for i in range(0, len(i420), 2))
    cw, ch = (w + 1) // 2, (h + 1) // 2
    size = w * h + 2 * cw * ch
    out = bytearray()
    for f in range(0, len(i420), size):
        y, c = i420[f:f + w * h], i420[f + w * h:f + size]
        for r in range(h):
            out += y[r * w:(r + 1) * w] + b"\x80" * (w % 2)
        out += b"\x80" * ((w + w % 2) * (h % 2))
        for r in range(ch):
            u, v = c[r * cw:(r + 1) * cw], c[(ch + r) * cw:(ch + r + 1) * cw]
            out += bytes(x for uv in zip(u, v) for x in uv)
    return bytes(out), len(i420) // size


VP9 = ["-c:v", "libvpx-vp9", "-b:v", "150k", "-auto-alt-ref", "1", "-lag-in-frames", "12"]
AV1 = ["-c:v", "libsvtav1", "-preset", "8", "-crf", "40"]
VIDEOS = {
    "vp8": (176, 144, 8, ["-c:v", "libvpx", "-b:v", "150k", "-auto-alt-ref", "1",
                          "-lag-in-frames", "12"]),
    "vp8-odd": (161, 97, 8, ["-c:v", "libvpx", "-b:v", "150k"]),
    "vp9": (176, 144, 8, VP9 + ["-colorspace", "bt709"]),
    "vp9-odd": (161, 97, 8, VP9),
    "vp9-10": (176, 144, 10, VP9 + ["-profile:v", "2"]),
    "av1": (176, 144, 8, AV1 + ["-colorspace", "bt709"]),
    "av1-odd": (161, 97, 8, ["-c:v", "libaom-av1", "-cpu-used", "8", "-crf", "40"]),
    "av1-10": (176, 144, 10, AV1),
}
with open(os.path.join(HERE, "video.txt"), "w", newline="\n") as table:
    for name, (w, h, bits, args) in VIDEOS.items():
        path = os.path.join(HERE, f"{name}.ivf")
        # testsrc draws in RGB, so odd sizes stay odd (testsrc2 rounds them).
        fmt = "yuv420p10le" if bits == 10 else "yuv420p"
        run("-f", "lavfi", "-i", f"testsrc=size={w}x{h}:rate=30", "-frames:v", "30",
            "-pix_fmt", fmt, *args, path)
        raw = run("-i", path, "-pix_fmt", fmt, "-f", "rawvideo", "-")
        pictures, frames = nv12(raw, w, h, bits == 10)
        assert frames == 30, name
        table.write(f"{name} {w} {h} {frames} {fnv1a(pictures):016x}\n")

# Files with a key frame every 15 frames.
CLIPS = {
    "clip-vp8.webm": ["-c:v", "libvpx"],
    "clip-vp9.webm": ["-c:v", "libvpx-vp9"],
    "clip-vp9.mp4": ["-c:v", "libvpx-vp9"],
    "clip-av1.webm": ["-c:v", "libaom-av1", "-cpu-used", "8"],
    "clip-av1.mp4": ["-c:v", "libaom-av1", "-cpu-used", "8"],
}
for name, args in CLIPS.items():
    run("-f", "lavfi", "-i", "testsrc=size=160x120:rate=30", "-frames:v", "30",
        "-pix_fmt", "yuv420p", *args, "-b:v", "100k", "-g", "15", "-keyint_min", "15",
        os.path.join(HERE, name))
