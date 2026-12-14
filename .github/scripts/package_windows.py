"""Package Windows Release binaries as a portable ZIP and optionally a per-user MSI."""

import argparse
from functools import partial
import hashlib
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import tomllib
from urllib.parse import urlsplit
import zipfile


ROOT = Path(__file__).resolve().parents[2]
PACKAGE_NAME = "ArcSafe-Windows-x64"
BINARY_NAMES = ("arcsafe.exe", "arcsafe-gui.exe")
MANIFEST = "SHA256SUMS.txt"


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def write_manifest(path, files):
    path.write_text(
        "".join(f"{digest(file)}  {file.name}\n" for file in files), encoding="ascii"
    )


def package(binary_dir, output):
    folder = output / PACKAGE_NAME
    folder.mkdir(parents=True, exist_ok=True)
    binaries = [
        Path(shutil.copyfile(binary_dir / name, folder / name)) for name in BINARY_NAMES
    ]
    docs = [
        Path(shutil.copyfile(ROOT / name, folder / Path(name).name))
        for name in ("LICENSE-MIT", "LICENSE-APACHE", "docs/WINDOWS-ar.md")
    ]
    manifest = folder / MANIFEST
    write_manifest(manifest, binaries)
    archive = folder.with_suffix(".zip")
    with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED) as bundle:
        for file in [*binaries, *docs, manifest]:
            bundle.write(file, file.name)
    with zipfile.ZipFile(archive) as bundle:
        if bad_file := bundle.testzip():
            raise RuntimeError(f"Portable archive failed its CRC check: {bad_file}")
        for binary in binaries:
            with bundle.open(binary.name) as stream:
                if hashlib.file_digest(stream, "sha256").hexdigest() != digest(binary):
                    raise RuntimeError(f"Portable archive payload differs: {binary.name}")
    return archive


def sign_file(binary, tool, thumbprint, timestamp_url):
    try:
        subprocess.run([
            tool, "sign", "/s", "My", "/sha1", thumbprint,
            "/fd", "SHA256", "/tr", timestamp_url, "/td", "SHA256", binary,
        ], check=True)
    except subprocess.CalledProcessError as error:
        raise RuntimeError(
            f"SignTool could not sign and timestamp {binary.name} (exit {error.returncode}). "
            "Check the SignTool output above, the code-signing certificate and its "
            "private key in Cert:\\CurrentUser\\My, and access to the timestamp server."
        ) from error
    try:
        subprocess.run([tool, "verify", "/pa", "/tw", binary], check=True)
    except subprocess.CalledProcessError as error:
        raise RuntimeError(
            f"SignTool could not verify the Authenticode signature and timestamp "
            f"of {binary.name} (exit {error.returncode})."
        ) from error


def sign_and_package(binary_dir, output, tool, thumbprint, timestamp_url):
    with tempfile.TemporaryDirectory(prefix="arcsafe-sign-") as folder:
        staging = Path(folder)
        for name in BINARY_NAMES:
            binary = Path(shutil.copyfile(binary_dir / name, staging / name))
            sign_file(binary, tool, thumbprint, timestamp_url)
        return package(staging, output)


def build_installer(wix, payload, installer, intermediate):
    with (ROOT / "Cargo.toml").open("rb") as manifest:
        version = tomllib.load(manifest)["workspace"]["package"]["version"]
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        raise ValueError(f"The MSI requires a three-part Cargo version: {version}")
    try:
        subprocess.run([
            wix, "build", ROOT / ".github/installer/ArcSafe.wxs", "-arch", "x64",
            "-d", f"Version={version}", "-d", f"Payload={payload}",
            "-d", f"Icon={ROOT / 'crates/gui/assets/arc-obsidian.ico'}",
            "-intermediateFolder", intermediate, "-pdbtype", "none", "-o", installer,
        ], check=True)
    except subprocess.CalledProcessError as error:
        raise RuntimeError(
            f"WiX could not build the Windows installer (exit {error.returncode})."
        ) from error


def package_release(binary_dir, output, wix, sign=None):
    output = output.absolute()
    if output.exists():
        raise ValueError(f"Release output already exists. Choose a new directory: {output}")
    output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="arcsafe-release-", dir=output.parent) as folder:
        work = Path(folder)
        staged_binaries = work / "binaries"
        staged_binaries.mkdir()
        for name in BINARY_NAMES:
            binary = Path(shutil.copyfile(binary_dir / name, staged_binaries / name))
            if sign:
                sign(binary)
        release = work / "release"
        archive = package(staged_binaries, release)
        payload = release / PACKAGE_NAME
        installer = release / f"{PACKAGE_NAME}.msi"
        build_installer(wix, payload, installer, work / "wix")
        if sign:
            sign(installer)
        binaries = [Path(shutil.copyfile(payload / name, release / name)) for name in BINARY_NAMES]
        write_manifest(release / MANIFEST, [installer, archive, *binaries])
        release.rename(output)
    return output


def signing_options(parser, args):
    if not args.sign:
        if any((args.certificate_thumbprint, args.timestamp_url, args.signtool)):
            parser.error("Signing options require --sign.")
        return None
    if not args.certificate_thumbprint:
        parser.error(r"--sign requires --certificate-thumbprint for a code-signing certificate in Cert:\CurrentUser\My.")
    thumbprint = args.certificate_thumbprint.replace(" ", "").upper()
    if not re.fullmatch(r"[A-F0-9]{40}", thumbprint):
        parser.error("--certificate-thumbprint must contain 40 hexadecimal digits.")
    try:
        url = urlsplit(args.timestamp_url or "")
        if url.scheme not in {"http", "https"} or not url.hostname:
            raise ValueError()
    except ValueError:
        parser.error("--sign requires --timestamp-url with an HTTP(S) RFC 3161 timestamp server.")
    tool = args.signtool or shutil.which("signtool.exe")
    if not tool or not Path(tool).is_file():
        parser.error("SignTool was not found. Install the Windows SDK and pass --signtool or add it to PATH.")
    return Path(tool).resolve(), thumbprint, args.timestamp_url


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary_dir", type=Path, help="Cargo Release directory")
    parser.add_argument("output", type=Path, help="Package destination")
    parser.add_argument("--installer", action="store_true", help="Build the complete release, including the x64 MSI")
    parser.add_argument("--wix", type=Path, help="Path to the WiX executable if absent from PATH")
    parser.add_argument("--sign", action="store_true", help="Sign both executables and, when requested, the MSI")
    parser.add_argument("--certificate-thumbprint", help=r"Certificate thumbprint in Cert:\CurrentUser\My")
    parser.add_argument("--timestamp-url", help="RFC 3161 timestamp server URL")
    parser.add_argument("--signtool", type=Path, help="Path to signtool.exe if absent from PATH")
    args = parser.parse_args()

    signing = signing_options(parser, args)
    if args.wix is not None and not args.installer:
        parser.error("--wix requires --installer.")
    if args.installer:
        wix = args.wix or shutil.which("wix.exe")
        if not wix or not Path(wix).is_file():
            parser.error("WiX was not found. Install the WiX Toolset and pass --wix or add it to PATH.")
        wix = Path(wix).resolve()
    try:
        if args.installer:
            sign = None
            if signing:
                tool, thumbprint, timestamp_url = signing
                sign = partial(sign_file, tool=tool, thumbprint=thumbprint, timestamp_url=timestamp_url)
            path = package_release(args.binary_dir, args.output, wix, sign)
        elif signing:
            path = sign_and_package(args.binary_dir, args.output, *signing)
        else:
            path = package(args.binary_dir, args.output)
        print(path.resolve())
    except (OSError, RuntimeError, ValueError) as error:
        parser.exit(1, f"Windows package failed: {error}\n")


if __name__ == "__main__":
    main()
