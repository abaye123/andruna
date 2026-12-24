#!/usr/bin/env python3
"""Builds the guest side of andruna-vulkan as Android ELF (ADR 0013).

Output:
  out/gles/<arch>/guest/vulkan/libvulkan.so
      the stub library (guest/libvulkan.c), freestanding, shipped with the
      GLES libraries. It has its own directory because an app sees it only
      on a PC with a usable driver.
  out/vulkan/<arch>/tests/vk_test, libvktest.so, vk_host
      tests/guest/vk_test.c, freestanding (no libc), as a program, as a
      library and as the program that loads the library

Usage: python crates/andruna-vulkan/tools/build_guest.py [--arch x64|arm64]

Needs llvm-mingw (ANDRUNA_LLVM_MINGW, default C:/tools/llvm-mingw), the
Vulkan headers (external/vulkan-headers of third_party/aosp, or
ANDRUNA_VULKAN_HEADERS) for the test, and andruna-gles's guest build
(libandruna_window.so) to link it; the test is skipped without them. vk_host
is a bionic program and needs the sysroot (out/guest/<arch>/sysroot, or
ANDRUNA_GUEST_SYSROOT).
"""

import argparse
import os
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "crates" / "andruna-gles" / "tools"))
from build_guest import TRIPLE, clang, run  # noqa: E402  (the same compiler and targets)

CRATE = ROOT / "crates" / "andruna-vulkan"
HEADERS = Path(os.environ.get("ANDRUNA_VULKAN_HEADERS", ROOT / "third_party/aosp/external/vulkan-headers"))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--arch", default="x64", choices=TRIPLE)
    a = ap.parse_args()
    out = ROOT / "out" / "vulkan" / a.arch
    gles = ROOT / "out" / "gles" / a.arch / "guest"
    lib = gles / "vulkan" / "libvulkan.so"
    for d in (lib.parent, out / "tests"):
        d.mkdir(parents=True, exist_ok=True)
    base = [clang(), f"--target={TRIPLE[a.arch]}", "-fuse-ld=lld", "-Wl,--build-id=sha1", "-O2", "-g", "-fPIC",
            "-ffreestanding", "-fno-stack-protector", "-Wall", "-Werror", "-nostdlib"]
    run(base + ["-shared", "-Wl,-soname,libvulkan.so", "-Wl,-z,max-page-size=16384", CRATE / "guest" / "libvulkan.c",
                "-o", lib])
    if not (HEADERS / "include/vulkan/vulkan.h").is_file() or not (gles / "libandruna_window.so").is_file():
        print(f"vk_test skipped: no Vulkan headers at {HEADERS} or no {gles / 'libandruna_window.so'}")
        return 0
    source = CRATE / "tests" / "guest" / "vk_test.c"
    exe = ["-fPIE", "-pie", "-Wl,--export-dynamic-symbol=main", "-Wl,--entry=main",
           "-Wl,--dynamic-linker=/system/bin/linker64"]
    use = ["-I", HEADERS / "include", source, "-Wl,--allow-shlib-undefined", f"-L{gles}", lib, "-landruna_window"]
    run(base + exe + use + ["-o", out / "tests" / "vk_test"])
    run(base + ["-shared", "-Wl,-soname,libvktest.so", "-Wl,-z,max-page-size=16384"] + use +
        ["-o", out / "tests" / "libvktest.so"])
    libs = Path(os.environ.get("ANDRUNA_GUEST_SYSROOT", ROOT / "out/guest" / a.arch / "sysroot")) / "usr/lib"
    if (libs / "libdl.so").is_file():
        run([x for x in base if x != "-ffreestanding"] + [
            "-DVK_HOST", "-fPIE", "-pie", "-Wl,--dynamic-linker=/system/bin/linker64", "-Wl,--allow-shlib-undefined",
            libs / "crtbegin_dynamic.o", source, libs / "libc.so", libs / "libdl.so", libs / "crtend_android.o",
            "-o", out / "tests" / "vk_host"])
    return 0


if __name__ == "__main__":
    sys.exit(main())
