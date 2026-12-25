"""Builds the apps of crates/andruna-sysd/tests/credentials_app.rs with
tests/headless-activity/build.py's steps: provider.apk, a credential provider
service (ADR 0282); impostor.apk, the same under another package name, which
the test does not give the provider's permission; client.apk, an app that
asks for credentials; and other.apk, the same under another name. The APKs
are committed so the test needs no SDK; rerun this script only to change the
apps.

usage: python tests/credentials-app/build.py
"""

import importlib.util
import os

HERE = os.path.dirname(os.path.abspath(__file__))


def main():
    spec = importlib.util.spec_from_file_location(
        "headless_build", os.path.join(HERE, "..", "headless-activity", "build.py"))
    b = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(b)
    for src, name, package in (("provider", "provider", None),
                               ("provider", "impostor", "org.andruna.credentials.impostor"),
                               ("client", "client", None),
                               ("client", "other", "org.andruna.credentials.other")):
        rename = ("--rename-manifest-package", package) if package else ()
        b.build(os.path.join(HERE, src), os.path.join(HERE, f"{name}.apk"),
                f"credentials-{name}", link_args=rename)


if __name__ == "__main__":
    main()
