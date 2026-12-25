"""Tests of build_components.py: python installer/components/build_components_test.py"""

import hashlib
import json
import shutil
import tempfile
import unittest
import zipfile
from pathlib import Path

import build_components as tool

ROOT = Path(__file__).resolve().parents[2]
APK = ROOT / "crates/andruna-pkg/tests/fixtures/real/fixture.apk"

FACTS = {
    "version": "1.0.0",
    "min_andruna": "0.1.0-alpha.6",
    "name": {"en": "Speech", "he": "\u05d3\u05d9\u05d1\u05d5\u05e8"},
    "description": {"en": "Recognises speech.", "he": "\u05de\u05d6\u05d4\u05d4 \u05d3\u05d9\u05d1\u05d5\u05e8."},
    "licences": [{"id": "Apache-2.0", "url": "https://www.apache.org/licenses/LICENSE-2.0"}],
    "source": "https://example.org/speech",
    "install": [["app.apk"]],
}


class BuildTest(unittest.TestCase):
    def setUp(self):
        self.work = Path(tempfile.mkdtemp(prefix="andruna-components-"))
        self.addCleanup(shutil.rmtree, self.work)
        self.sources = self.work / "sources"
        self.sources.mkdir()
        self.output = self.work / "output"

    def add(self, name="speech", **changes):
        folder = self.sources / name
        folder.mkdir()
        (folder / "component.json").write_text(json.dumps(FACTS | changes), "utf-8")
        (folder / "LICENSE.txt").write_text("the licence", "utf-8")
        shutil.copy(APK, folder / "app.apk")
        return folder

    def build(self):
        return tool.build(self.sources, self.output, 7)

    def refused(self, words):
        with self.assertRaises(tool.Refused) as e:
            self.build()
        self.assertIn(words, str(e.exception))

    def test_no_package_makes_an_empty_list(self):
        self.assertEqual([], self.build()["packages"])

    def test_one_package(self):
        self.add()
        p = self.build()["packages"][0]
        self.assertEqual("speech-1.0.0.zip", p["file"])
        self.assertEqual(hashlib.sha256((self.output / p["file"]).read_bytes()).hexdigest(), p["sha256"])
        self.assertEqual(["LICENSE.txt", "app.apk"], sorted(c["name"] for c in p["contents"]))
        step = p["steps"][0]
        self.assertEqual(("install", ["app.apk"]), (step["step"], step["files"]))
        self.assertEqual("org.andruna.fixture", step["package"])
        self.assertRegex(step["signer"], "^[0-9a-f]{64}$")

    def test_several_packages_and_the_same_zip_again(self):
        self.add("one")
        self.add("two")
        first = self.build()
        self.assertEqual(["one", "two"], [p["id"] for p in first["packages"]])
        self.output = self.work / "again"
        self.assertEqual(first, self.build())

    def test_a_licence_that_is_not_known_is_refused(self):
        self.add(licences=[{"id": "CC-BY-NC-4.0", "url": "https://example.org"}])
        self.refused("CC-BY-NC-4.0")

    def test_the_licence_text_must_be_there(self):
        (self.add() / "LICENSE.txt").unlink()
        self.refused("licence's text")

    def test_an_unknown_field_is_refused(self):
        self.add(run="setup.exe")
        self.refused("exactly")

    def test_an_apk_in_no_step_is_refused(self):
        shutil.copy(APK, self.add() / "other.apk")
        self.refused("every APK")

    def test_one_app_twice_is_refused(self):
        folder = self.add(install=[["app.apk"], ["again.apk"]])
        shutil.copy(APK, folder / "again.apk")
        self.refused("two apps")

    def test_a_folder_is_refused(self):
        (self.add() / "more").mkdir()
        self.refused("no folders")

    def test_an_unsigned_apk_is_refused(self):
        folder = self.add()
        with zipfile.ZipFile(APK) as signed, zipfile.ZipFile(folder / "app.apk", "w") as plain:
            plain.writestr("AndroidManifest.xml", signed.read("AndroidManifest.xml"))
        self.refused("no APK signature")

    def test_googles_apps_are_refused(self):
        other = "0" * 64
        for package in ("com.google.android.tts", "com.android.vending", "com.google.android.googlequicksearchbox"):
            with self.assertRaises(tool.Refused):
                tool.refuse_googles(package, b"CN=somebody", other)
        for certificate, signer in ((b"O=Google Inc.", other), (b"O=Google LLC", other), (b"", next(iter(tool.GOOGLE_SIGNERS)))):
            with self.assertRaises(tool.Refused):
                tool.refuse_googles("org.example.app", certificate, signer)
        tool.refuse_googles("com.googley.app", b"CN=somebody", other)

    def test_check_finds_a_changed_zip(self):
        self.add()
        name = self.build()["packages"][0]["file"]
        data = bytearray((self.output / name).read_bytes())
        data[len(data) // 2] ^= 1
        (self.output / name).write_bytes(data)
        with self.assertRaises(tool.Refused):
            tool.check(self.output)

    def test_check_finds_a_file_that_is_not_listed(self):
        self.add()
        name = self.build()["packages"][0]["file"]
        with zipfile.ZipFile(self.output / name, "a") as z:
            z.writestr("../evil.txt", "x")
        path = self.output / "catalogue.json"
        listed = json.loads(path.read_text("utf-8"))
        listed["packages"][0] |= {"size": (self.output / name).stat().st_size, "sha256": tool.file_digest(self.output / name)}
        path.write_text(json.dumps(listed), "utf-8")
        with self.assertRaises(tool.Refused) as e:
            tool.check(self.output)
        self.assertIn("other files", str(e.exception))


if __name__ == "__main__":
    unittest.main()
