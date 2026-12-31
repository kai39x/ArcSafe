"""Check the signing contract without a certificate or timestamp service."""

from contextlib import redirect_stderr, redirect_stdout
import hashlib
import io
from pathlib import Path
import subprocess
import sys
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
        self.tool = workspace.resolve() / "signtool.exe"
        self.wix = workspace.resolve() / "wix.exe"
        self.tool.touch()
        self.wix.touch()
        self.installer = self.archive.with_suffix(".msi")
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

    def test_packaged_files_and_manifest_come_from_verified_copies(self):
        self.check_package(signed=True, full=False)

    def test_warning_for_gui_timestamp_preserves_existing_package(self):
        release.package(self.binaries, self.output)
        original = self.archive.read_bytes()

        def warn_on_gui_verification(args, *, check):
            self.fake_sign_tool(args, check=check)
            if args[1] == "verify" and args[-1].name == "arcsafe-gui.exe":
                raise subprocess.CalledProcessError(2, args)

        with patch.object(release.subprocess, "run", side_effect=warn_on_gui_verification):
            with self.assertRaisesRegex(RuntimeError, r"signature and timestamp of arcsafe-gui\.exe"):
                release.sign_and_package(
                    self.binaries, self.output, self.tool, self.thumbprint, self.timestamp
                )
        self.assertEqual(self.archive.read_bytes(), original)
        for name in release.BINARY_NAMES:
            self.assertEqual((self.output / self.archive.stem / name).read_bytes(), name.encode("ascii"))

    def run_packager(self, *, signed, full, failure=None):
        argv = ["package_windows.py", str(self.binaries), str(self.output)]
        if full:
            argv.extend(["--installer", "--wix", str(self.wix)])
        if signed:
            argv.extend(["--sign", "--signtool", str(self.tool),
                         "--certificate-thumbprint", self.thumbprint,
                         "--timestamp-url", self.timestamp])
        events = []
        expected = []
        if signed:
            expected.extend((verb, name) for name in release.BINARY_NAMES
                            for verb in ("sign", "verify"))
        expected.append(("manifest", "portable"))
        if full:
            expected.append(("build", self.installer.name))
            if signed:
                expected.extend((verb, self.installer.name) for verb in ("sign", "verify"))
            expected.append(("manifest", "release"))

        write_manifest = release.write_manifest

        def record_manifest(path, files):
            kind = "portable" if path.parent.name == self.archive.stem else "release"
            events.append(("manifest", kind))
            write_manifest(path, files)

        def run_tool(args, *, check):
            self.assertTrue(check)
            self.assertFalse(self.output.exists())
            tool, verb, *_, path = args
            events.append((verb, path.name))
            if tool == self.wix:
                self.assertEqual(verb, "build")
                payload_arg = next(str(a) for a in args if str(a).startswith("Payload="))
                payload = Path(payload_arg.removeprefix("Payload="))
                for name in release.BINARY_NAMES:
                    self.assertEqual((payload / name).read_bytes(), self.expected_exe(name, signed))
                path.write_bytes(b"installer")
            else:
                self.fake_sign_tool(args, check=check)
                if failure and events[-1] == failure[:2]:
                    raise subprocess.CalledProcessError(failure[2], args)

        with (
            patch.object(sys, "argv", argv),
            patch.object(release.subprocess, "run", side_effect=run_tool),
            patch.object(release, "write_manifest", record_manifest),
            redirect_stdout(io.StringIO()) as stdout,
            redirect_stderr(io.StringIO()) as stderr,
        ):
            if failure:
                with self.assertRaises(SystemExit) as error:
                    release.main()
                self.assertEqual(error.exception.code, 1)
                self.assertIn(f"{failure[1]} (exit {failure[2]})", stderr.getvalue())
                self.assertEqual(stdout.getvalue(), "")
                self.assertFalse(self.output.exists())
                expected = expected[:expected.index(failure[:2]) + 1]
            else:
                release.main()
                output = self.output if full else self.archive
                self.assertEqual(stdout.getvalue().strip(), str(output.resolve()))
        self.assertEqual(events, expected)
        for name in release.BINARY_NAMES:
            self.assertEqual((self.binaries / name).read_bytes(), name.encode("ascii"))

    @staticmethod
    def expected_exe(name, signed):
        return name.encode("ascii") + (b" signed" if signed else b"")

    def check_package(self, *, signed, full):
        self.run_packager(signed=signed, full=full)
        binaries = {name: self.expected_exe(name, signed) for name in release.BINARY_NAMES}

        def check_manifest(data, files):
            self.assertCountEqual(data.decode("ascii").splitlines(), [
                f"{hashlib.sha256(contents).hexdigest()}  {name}"
                for name, contents in files.items()
            ])

        with zipfile.ZipFile(self.archive) as bundle:
            check_manifest(bundle.read("SHA256SUMS.txt"), binaries)
            for name, contents in binaries.items():
                self.assertEqual(bundle.read(name), contents)
                self.assertEqual((self.output / self.archive.stem / name).read_bytes(), contents)
        if full:
            files = {**binaries, self.archive.name: self.archive.read_bytes(),
                     self.installer.name: b"installer signed" if signed else b"installer"}
            for name, contents in files.items():
                self.assertEqual((self.output / name).read_bytes(), contents)
            check_manifest((self.output / "SHA256SUMS.txt").read_bytes(), files)
        else:
            self.assertFalse(self.installer.exists())
            self.assertFalse((self.output / "SHA256SUMS.txt").exists())

    def test_full_release_verifies_exes_before_build_and_msi_before_final_hashes(self):
        self.check_package(signed=True, full=True)

    def test_unsigned_full_release_never_calls_signtool(self):
        self.check_package(signed=False, full=True)

    def test_unsigned_portable_never_calls_external_tools(self):
        self.check_package(signed=False, full=False)

    def test_signing_errors_verification_errors_and_warnings_publish_nothing(self):
        for full in (False, True):
            names = [*release.BINARY_NAMES]
            if full:
                names.append(self.installer.name)
            for name in names:
                for verb in ("sign", "verify"):
                    for code in (1, 2):
                        with self.subTest(full=full, name=name, verb=verb, code=code):
                            self.run_packager(signed=True, full=full, failure=(verb, name, code))


if __name__ == "__main__":
    unittest.main()
