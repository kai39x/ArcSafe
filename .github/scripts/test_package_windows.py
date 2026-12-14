"""Check the signing contract without a certificate or timestamp service."""

import hashlib
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import package_windows as release


class SigningTests(unittest.TestCase):
    def setUp(self):
        workspace = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.binaries = workspace / "cargo release"
        self.binaries.mkdir()
        self.output = workspace / "portable"
        self.archive = self.output / "ArcSafe-Windows-x64.zip"
        self.thumbprint = "A" * 40
        self.timestamp = "http://timestamp.example.test"
        self.tool = "signtool.exe"
        for name in release.BINARY_NAMES:
            (self.binaries / name).write_bytes(name.encode("ascii"))

    def fake_sign_tool(self, args, *, check):
        self.assertTrue(check)
        tool, verb, *options, binary = args
        self.assertEqual(tool, self.tool)
        self.assertNotEqual(binary.parent, self.binaries)
        if verb == "sign":
            self.assertEqual(options, [
                "/s", "My", "/sha1", self.thumbprint, "/fd", "SHA256",
                "/tr", self.timestamp, "/td", "SHA256",
            ])
            binary.write_bytes(binary.read_bytes() + b" signed")
        else:
            self.assertEqual(verb, "verify")
            self.assertEqual(options, ["/pa", "/tw"])
            self.assertTrue(binary.read_bytes().endswith(b" signed"))

    def sign(self):
        release.sign_and_package(
            self.binaries, self.output, self.tool, self.thumbprint, self.timestamp
        )

    def test_packaged_files_and_manifest_come_from_verified_copies(self):
        with patch.object(release.subprocess, "run", side_effect=self.fake_sign_tool) as tool:
            self.sign()
        self.assertEqual(
            [(call.args[0][1], call.args[0][-1].name) for call in tool.call_args_list],
            [(verb, name) for name in release.BINARY_NAMES for verb in ("sign", "verify")],
        )
        with zipfile.ZipFile(self.archive) as bundle:
            manifest = bundle.read("SHA256SUMS.txt").decode("ascii").splitlines()
            for name in release.BINARY_NAMES:
                unsigned = name.encode("ascii")
                signed = bundle.read(name)
                self.assertEqual(signed, unsigned + b" signed")
                self.assertEqual((self.binaries / name).read_bytes(), unsigned)
                self.assertEqual((self.output / self.archive.stem / name).read_bytes(), signed)
                self.assertIn(f"{hashlib.sha256(signed).hexdigest()}  {name}", manifest)

    def test_warning_for_gui_timestamp_preserves_existing_package(self):
        release.package(self.binaries, self.output)
        original = self.archive.read_bytes()

        def warn_on_gui_verification(args, *, check):
            self.fake_sign_tool(args, check=check)
            if args[1] == "verify" and args[-1].name == "arcsafe-gui.exe":
                raise subprocess.CalledProcessError(2, args)

        with patch.object(release.subprocess, "run", side_effect=warn_on_gui_verification):
            with self.assertRaisesRegex(RuntimeError, r"signature and timestamp of arcsafe-gui\.exe"):
                self.sign()
        self.assertEqual(self.archive.read_bytes(), original)
        for name in release.BINARY_NAMES:
            self.assertEqual((self.output / self.archive.stem / name).read_bytes(), name.encode("ascii"))

    def test_full_release_signs_msi_after_embedding_the_verified_binaries(self):
        signed = []

        def sign(path):
            signed.append(path.name)
            path.write_bytes(path.read_bytes() + b" signed")

        def build(_wix, payload, installer, _intermediate):
            self.assertEqual(signed, list(release.BINARY_NAMES))
            for name in release.BINARY_NAMES:
                self.assertEqual((payload / name).read_bytes(), name.encode("ascii") + b" signed")
            installer.write_bytes(b"installer")

        with patch.object(release, "build_installer", side_effect=build):
            release.package_release(self.binaries, self.output, "wix.exe", sign)
        self.assertEqual(signed, [*release.BINARY_NAMES, "ArcSafe-Windows-x64.msi"])
        manifest = (self.output / "SHA256SUMS.txt").read_text(encoding="ascii")
        for name in [*release.BINARY_NAMES, self.archive.name, "ArcSafe-Windows-x64.msi"]:
            self.assertIn(f"{release.digest(self.output / name)}  {name}\n", manifest)

    def test_msi_signing_failure_publishes_no_release(self):
        def sign(path):
            if path.suffix == ".msi":
                raise RuntimeError("Installer signature did not verify")

        def build(_wix, _payload, installer, _intermediate):
            installer.write_bytes(b"installer")

        with patch.object(release, "build_installer", side_effect=build):
            with self.assertRaisesRegex(RuntimeError, "Installer signature"):
                release.package_release(self.binaries, self.output, "wix.exe", sign)
        self.assertFalse(self.output.exists())


if __name__ == "__main__":
    unittest.main()
