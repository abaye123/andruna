"""Builds and checks the packages of extra components (ADR 0286).

    build_components.py build <sources> <output> [--serial N]
    build_components.py check <output>

<sources> has one folder per package, named after its id, with
component.json and the files to pack (README.md in this folder says what
goes into it). <output> gets a zip per package and catalogue.json, which the
maintainer signs with signtool; this program never touches the certificate.

`build` ends with `check`, which reads the output again from the disk.
Everything it refuses, the manager refuses too, except for two rules only
this program can apply: the licence must be on the list below, and no
certificate of an APK may name Google.

Python's standard library only.
"""

import argparse
import datetime
import hashlib
import json
import re
import struct
import sys
import zipfile
from pathlib import Path

FORMAT = "andruna-components"
FORMAT_VERSION = 1
MAX_PACKAGE = 4 * 1024**3
MAX_UNPACKED = 8 * 1024**3
MAX_FILES = 64
MAX_PACKAGES = 200

# Licences that let anybody give the work on. A new one is added here after
# reading it. Non-commercial, research-only and "ask us" licences are not.
LICENCES = {
    "0BSD", "AGPL-3.0-only", "AGPL-3.0-or-later", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "CC-BY-4.0",
    "CC-BY-SA-4.0", "CC0-1.0", "GPL-2.0-only", "GPL-2.0-or-later", "GPL-3.0-only", "GPL-3.0-or-later", "ISC",
    "LGPL-2.1-only", "LGPL-2.1-or-later", "LGPL-3.0-only", "LGPL-3.0-or-later", "MIT", "MPL-2.0", "OFL-1.1",
    "Unlicense", "Zlib",
}

GOOGLE_SIGNERS = {"f0fd6c5b410f25cb25c3b53346c8972fae30f8ee7411df910480ad6b2d60db83"}

FILE_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,99}")
DEVICE = re.compile(r"(con|prn|aux|nul|com[0-9]|lpt[0-9])(\..*)?", re.IGNORECASE)
IDENTIFIER = re.compile(r"[a-z0-9][a-z0-9-]{0,59}")
PACKAGE = re.compile(r"[A-Za-z][A-Za-z0-9_]*(\.[A-Za-z][A-Za-z0-9_]*)+")
VERSION = re.compile(r"(0|[1-9][0-9]*)(\.(0|[1-9][0-9]*)){2}(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?")


class Refused(Exception):
    """A rule is broken; nothing may be published."""


def need(condition, message):
    if not condition:
        raise Refused(message)


# --- APK files -----------------------------------------------------------


def manifest_package(data):
    """The package name in a binary AndroidManifest.xml."""
    need(len(data) >= 8 and struct.unpack_from("<H", data)[0] == 0x0003, "AndroidManifest.xml is not binary XML")
    strings, at = [], 8
    while at + 8 <= len(data):
        kind, header, size = struct.unpack_from("<HHI", data, at)
        need(size >= 8 and at + size <= len(data), "AndroidManifest.xml is damaged")
        if kind == 0x0001:
            strings = string_pool(data, at, header)
        elif kind == 0x0102:
            # ResXMLTree_attrExt: namespace, name, attribute start, size and count.
            name, start, step, count = struct.unpack_from("<I3H", data, at + header + 4)
            need(strings[name] == "manifest", "AndroidManifest.xml has another root")
            for i in range(count):
                _, attribute, raw = struct.unpack_from("<iIi", data, at + header + start + i * step)
                if strings[attribute] == "package" and raw >= 0:
                    return strings[raw]
            break
        at += size
    raise Refused("AndroidManifest.xml has no package name")


def string_pool(data, at, header):
    count, _, flags, start = struct.unpack_from("<4I", data, at + 8)
    result = []
    for i in range(count):
        p = at + start + struct.unpack_from("<I", data, at + header + 4 * i)[0]
        if flags & 0x100:  # UTF-8: the length in characters, then in bytes
            p += 2 if data[p] & 0x80 else 1
            length = data[p]
            p += 1
            if length & 0x80:
                length = (length & 0x7F) << 8 | data[p]
                p += 1
            result.append(data[p : p + length].decode("utf-8", "replace"))
        else:
            length = struct.unpack_from("<H", data, p)[0]
            p += 2
            if length & 0x8000:
                length = (length & 0x7FFF) << 16 | struct.unpack_from("<H", data, p)[0]
                p += 2
            result.append(data[p : p + 2 * length].decode("utf-16-le", "replace"))
    return result


def prefixed(data):
    """The first part of data with a 32-bit length before it, and the rest."""
    need(len(data) >= 4, "the APK signature is damaged")
    size = struct.unpack_from("<I", data)[0]
    need(4 + size <= len(data), "the APK signature is damaged")
    return data[4 : 4 + size], data[4 + size :]


def signing_certificate(path):
    """
    The signer's certificate from the APK signing block (scheme 3.1, 3 or 2).
    Only read, not verified: sysd verifies it at the install, and the
    manager compares it with what this program writes into the catalogue.
    """
    with open(path, "rb") as f:
        f.seek(0, 2)
        length = f.tell()
        f.seek(max(0, length - 65557))
        tail = f.read()
        end = tail.rfind(b"PK\x05\x06")
        need(end >= 0, f"{path.name} is not an APK")
        directory = struct.unpack_from("<I", tail, end + 16)[0]
        need(directory >= 32, f"{path.name} has no APK signature of scheme 2 or 3")
        f.seek(directory - 24)
        footer = f.read(24)
        need(footer[8:] == b"APK Sig Block 42", f"{path.name} has no APK signature of scheme 2 or 3")
        size = struct.unpack_from("<Q", footer)[0]
        need(32 <= size <= directory - 8, "the APK signature is damaged")
        f.seek(directory - size)
        block = f.read(size - 24)
    schemes = {}
    while len(block) >= 12:
        size, scheme = struct.unpack_from("<QI", block)
        need(4 <= size <= len(block) - 8, "the APK signature is damaged")
        schemes[scheme] = block[12 : 8 + size]
        block = block[8 + size :]
    for scheme in (0x1B93AD61, 0xF05368C0, 0x7109871A):
        if scheme in schemes:
            signers, _ = prefixed(schemes[scheme])
            signer, more = prefixed(signers)
            need(not more, f"{path.name} has several signers")
            signed, _ = prefixed(signer)
            _, rest = prefixed(signed)  # digests
            certificates, _ = prefixed(rest)
            return prefixed(certificates)[0]
    raise Refused(f"{path.name} has no APK signature of scheme 2 or 3")


def refuse_googles(package, certificate, signer):
    lower = package.lower()
    for prefix in ("com.google", "com.android"):
        need(lower != prefix and not lower.startswith(prefix + "."), f"{package} is Google's: it is never in a package")
    # Also keys Google makes and holds for others (Play App Signing): their
    # certificates name Google, and such an APK comes from its store.
    need(b"google" not in certificate.lower() and signer not in GOOGLE_SIGNERS, f"{package} is signed with a certificate of Google's")


def read_apk(path):
    """The package name and the signer's SHA-256 of an APK that may be given out."""
    try:
        with zipfile.ZipFile(path) as apk:
            package = manifest_package(apk.read("AndroidManifest.xml"))
    except (zipfile.BadZipFile, KeyError, struct.error, IndexError) as e:
        raise Refused(f"{path.name} is not an APK: {e}") from e
    certificate = signing_certificate(path)
    signer = hashlib.sha256(certificate).hexdigest()
    refuse_googles(package, certificate, signer)
    return package, signer


# --- packages ------------------------------------------------------------


def digest(stream):
    return hashlib.file_digest(stream, "sha256").hexdigest()


def file_digest(path):
    with open(path, "rb") as f:
        return digest(f)


def check_name(name):
    need(FILE_NAME.fullmatch(name) and not name.endswith(".") and not DEVICE.fullmatch(name), f"{name}: only plain file names of letters, digits, '.', '_' and '-'")


def check_text(value, what, longest):
    need(isinstance(value, dict) and set(value) == {"en", "he"}, f"{what} needs en and he, and nothing else")
    for text in value.values():
        need(isinstance(text, str) and text.strip() and len(text) <= longest, f"{what}: empty, or longer than {longest}")
        need(all(c == "\n" or (ord(c) >= 32 and not 127 <= ord(c) < 160) for c in text), f"{what} has control characters")


def check_link(value, what):
    need(isinstance(value, str) and value.startswith("https://") and len(value) <= 500 and not re.search(r"\s", value), f"{what} must be an https link")


def check_facts(p):
    """The rules for what component.json says; the same fields are in the catalogue."""
    need(isinstance(p["id"], str) and IDENTIFIER.fullmatch(p["id"]), "id: small letters, digits and '-'")
    for key in ("version", "min_andruna"):
        need(isinstance(p[key], str) and VERSION.fullmatch(p[key]), f"{key}: a version as 1.0.0")
    check_text(p["name"], "name", 100)
    check_text(p["description"], "description", 1000)
    check_link(p["source"], "source")
    need(isinstance(p["licences"], list) and 1 <= len(p["licences"]) <= 8, "licences: at least one")
    for licence in p["licences"]:
        need(isinstance(licence, dict) and set(licence) == {"id", "url"}, "a licence has id and url")
        need(licence["id"] in LICENCES, f"licence {licence['id']} is not one that is known to allow giving the work on")
        check_link(licence["url"], "a licence's url")


def build_package(folder, output):
    facts = json.loads((folder / "component.json").read_text("utf-8"))
    keys = {"version", "min_andruna", "name", "description", "licences", "source", "install"}
    need(isinstance(facts, dict) and set(facts) == keys, f"component.json must have exactly {sorted(keys)}")
    install = facts.pop("install")
    entry = {"id": folder.name, **facts}
    check_facts(entry)
    files = sorted((f for f in folder.iterdir() if f.name != "component.json"), key=lambda f: f.name)
    need(1 <= len(files) <= MAX_FILES, f"1 to {MAX_FILES} files")
    for f in files:
        need(f.is_file(), f"{f.name}: no folders")
        check_name(f.name)
        need(f.stat().st_size > 0, f"{f.name} is empty")
    need(any(re.match(r"(licen[cs]e|copying|notice)", f.name, re.IGNORECASE) for f in files), "the licence's text (LICENSE.txt) must be in the package")
    need(isinstance(install, list) and install and all(isinstance(a, list) and a for a in install), "install: a list of apps, each a list of its APK files")
    listed = [name for app in install for name in app]
    apks = [f.name for f in files if f.name.lower().endswith(".apk")]
    need(sorted(listed) == sorted(apks), "install must name every APK in the folder once, and nothing else")
    steps = []
    for app in install:
        found = {read_apk(folder / name) for name in app}
        need(len(found) == 1, f"{', '.join(app)} are not one app of one signer")
        package, signer = found.pop()
        need(PACKAGE.fullmatch(package), f"{package} is no package name")
        need(all(s["package"] != package for s in steps), f"{package} is in two apps of install")
        steps.append({"step": "install", "package": package, "signer": signer, "files": app})
    name = f"{entry['id']}-{entry['version']}.zip"
    with zipfile.ZipFile(output / name, "x", zipfile.ZIP_DEFLATED) as package:
        for f in files:
            # A fixed date: the same files make the same zip.
            info = zipfile.ZipInfo(f.name, (2020, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            info.file_size = f.stat().st_size
            with open(f, "rb") as source, package.open(info, "w") as target:
                while part := source.read(1 << 20):
                    target.write(part)
    entry |= {
        "file": name,
        "size": (output / name).stat().st_size,
        "sha256": file_digest(output / name),
        "contents": [{"name": f.name, "size": f.stat().st_size, "sha256": file_digest(f)} for f in files],
        "steps": steps,
    }
    return entry


def build(sources, output, serial):
    folders = sorted(f for f in sources.iterdir() if f.is_dir())
    output.mkdir(parents=True, exist_ok=True)
    need(not any(output.iterdir()), f"{output} is not empty")
    packages = []
    for folder in folders:
        try:
            packages.append(build_package(folder, output))
        except (Refused, OSError, ValueError) as e:
            raise Refused(f"{folder.name}: {e}") from e
    catalogue = {"format": FORMAT, "format_version": FORMAT_VERSION, "serial": serial, "packages": packages}
    (output / "catalogue.json").write_text(json.dumps(catalogue, ensure_ascii=False, indent=2) + "\n", "utf-8", newline="\n")
    check(output)
    return catalogue


def check(output):
    """Reads the output as the manager will: the list, then every zip against it."""
    catalogue = json.loads((output / "catalogue.json").read_text("utf-8"))
    need(set(catalogue) == {"format", "format_version", "serial", "packages"}, "catalogue.json has other fields")
    need((catalogue["format"], catalogue["format_version"]) == (FORMAT, FORMAT_VERSION), "another format")
    need(isinstance(catalogue["serial"], int) and catalogue["serial"] > 0, "serial")
    ids = [p["id"] for p in catalogue["packages"]]
    need(len(ids) == len(set(ids)), "an id is there twice")
    need(len(ids) <= MAX_PACKAGES, f"more than {MAX_PACKAGES} packages")
    for p in catalogue["packages"]:
        check_facts(p)
        path = output / p["file"]
        check_name(p["file"])
        need(path.stat().st_size == p["size"] <= MAX_PACKAGE and file_digest(path) == p["sha256"], f"{p['file']} is not the listed file")
        contents = {c["name"]: c for c in p["contents"]}
        need(sum(c["size"] for c in p["contents"]) <= MAX_UNPACKED, f"{p['file']} is too large")
        with zipfile.ZipFile(path) as package:
            need(sorted(package.namelist()) == sorted(contents), f"{p['file']} has other files than listed")
            for info in package.infolist():
                check_name(info.filename)
                need(info.file_size == contents[info.filename]["size"], f"{info.filename}: size")
                with package.open(info) as f:
                    need(digest(f) == contents[info.filename]["sha256"], f"{info.filename}: SHA-256")
    return catalogue


def main(arguments):
    parser = argparse.ArgumentParser(description="Builds and checks the packages of extra components (ADR 0286).")
    commands = parser.add_subparsers(dest="command", required=True)
    b = commands.add_parser("build")
    b.add_argument("sources", type=Path)
    b.add_argument("output", type=Path)
    b.add_argument("--serial", type=int, help="must grow with every list published; the time (UTC) by default")
    commands.add_parser("check").add_argument("output", type=Path)
    a = parser.parse_args(arguments)
    try:
        if a.command == "build":
            serial = a.serial or int(datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%d%H%M"))
            catalogue = build(a.sources, a.output, serial)
        else:
            catalogue = check(a.output)
    except (Refused, OSError, ValueError, KeyError, TypeError, zipfile.BadZipFile) as e:
        print(f"refused: {e}", file=sys.stderr)
        return 1
    print(f"list {catalogue['serial']}, {len(catalogue['packages'])} package(s)")
    for p in catalogue["packages"]:
        print(f"  {p['file']}: {p['size']} bytes, installs {', '.join(s['package'] for s in p['steps'])}")
    print("next: sign catalogue.json (installer/components/README.md)")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
