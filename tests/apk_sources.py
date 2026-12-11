"""Checks that the committed test APKs were built from the committed sources.

tests/headless-activity/build.py, which builds most of them, puts the hash
of the source tree into the APK (assets/andruna-source.txt: the directory
below tests/ and the SHA-256 of its files, independent of line endings).
This script compares it with the sources in the checkout. It decides from
the contents only, not from dates or the commit history, so a checkout, a
merge or a shallow clone cannot make it fail; an APK without the entry
(built before it existed, or by a script of its own) is counted and not
judged.

usage: python tests/apk_sources.py
       exits 1 when an APK is not the one its sources make
"""

import hashlib
import os
import sys
import zipfile

TESTS = os.path.dirname(os.path.abspath(__file__))
ENTRY = "assets/andruna-source.txt"


def tree_hash(root):
    """SHA-256 of the names and contents of the files below `root`. Text is
    read with LF, as git may check it out with CRLF."""
    files = []
    for d, _, names in os.walk(root):
        files += [os.path.join(d, n) for n in names]
    h = hashlib.sha256()
    for name, path in sorted((os.path.relpath(f, root).replace(os.sep, "/"), f) for f in files):
        with open(path, "rb") as f:
            data = f.read()
        if b"\0" not in data:
            data = data.replace(b"\r\n", b"\n")
        h.update(f"{name}\0{len(data)}\0".encode())
        h.update(data)
    return h.hexdigest()


def describe(src):
    """The entry's text for an APK built from `src`, or None when the
    sources are not a directory of tests/ (a generated copy)."""
    rel = os.path.relpath(os.path.abspath(src), TESTS).replace(os.sep, "/")
    if rel.startswith("..") or os.path.isabs(rel):
        return None
    return f"{rel} {tree_hash(src)}\n"


def main():
    stale, checked, unknown = [], 0, 0
    for d, _, names in os.walk(TESTS):
        for n in sorted(names):
            if not n.endswith(".apk"):
                continue
            apk = os.path.join(d, n)
            rel = os.path.relpath(apk, TESTS).replace(os.sep, "/")
            with zipfile.ZipFile(apk) as z:
                if ENTRY not in z.namelist():
                    unknown += 1
                    continue
                src, want = z.read(ENTRY).decode().split()
            checked += 1
            if not os.path.isdir(os.path.join(TESTS, src)):
                stale.append(f"tests/{rel}: its source tests/{src} does not exist")
            elif tree_hash(os.path.join(TESTS, src)) != want:
                stale.append(f"tests/{rel}: tests/{src} changed after it was built; "
                             f"run its build.py and commit the APK")
    for s in stale:
        print(s)
    print(f"test APKs: {checked} checked, {len(stale)} not from the committed sources, "
          f"{unknown} without a recorded source")
    return 1 if stale else 0


if __name__ == "__main__":
    sys.exit(main())
