"""Builds owner.apk, sister.apk and stranger.apk from owner/, sister/ and
stranger/ with tests/headless-activity/build.py's steps. The owner and its
sister are then signed with one key made for the run; the stranger keeps the
key of its own, so it has another certificate. The APKs are committed so
crates/andruna-sysd/tests/accounts_app.rs needs no SDK; rerun this script
only to change the apps, always all three.

usage: python tests/accounts-app/build.py
"""

import importlib.util
import os
import shutil
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))


def main():
    spec = importlib.util.spec_from_file_location(
        "headless_build", os.path.join(HERE, "..", "headless-activity", "build.py"))
    b = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(b)
    for name in ("owner", "sister", "stranger"):
        b.build(os.path.join(HERE, name), os.path.join(HERE, f"{name}.apk"),
                f"accounts-{name}")
    # Inside the checkout's out directory, never outside the repository.
    work = tempfile.mkdtemp(prefix="sign-", dir=os.path.join(HERE, "..", "..", "out",
                                                             "accounts-owner"))
    try:
        ks = os.path.join(work, "key.p12")
        b.run("keytool", "-genkeypair", "-keystore", ks, "-storetype", "PKCS12",
              "-storepass", "accounts", "-alias", "accounts", "-keyalg", "EC",
              "-groupname", "secp256r1", "-dname", "CN=Andruna accounts test",
              "-validity", "36500")
        for name in ("owner", "sister"):
            b.run(os.path.join(b.sdk()[0], "apksigner.bat"), "sign", "--ks", ks,
                  "--ks-pass", "pass:accounts", "--v1-signing-enabled", "false",
                  "--v2-signing-enabled", "true", "--v3-signing-enabled", "true",
                  "--v4-signing-enabled", "false", "--min-sdk-version", "26",
                  os.path.join(HERE, f"{name}.apk"))
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
