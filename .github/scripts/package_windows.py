"""Package the two existing Release executables, optionally signing copies first."""

import argparse
import hashlib
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
from urllib.parse import urlsplit
import zipfile


BINARY_NAMES = ("arcsafe.exe", "arcsafe-gui.exe")


def package(binary_dir, output):
    root = Path(__file__).resolve().parents[2]
    folder = output / "ArcSafe-Windows-x64"
    folder.mkdir(parents=True, exist_ok=True)
    sources = [binary_dir / name for name in BINARY_NAMES]
    hashes = []
    for binary in sources:
        digest = hashlib.sha256(binary.read_bytes()).hexdigest()
        hashes.append(f"{digest}  {binary.name}")
    manifest = folder / "SHA256SUMS.txt"
    manifest.write_text("\n".join(hashes) + "\n", encoding="ascii")
    files = [manifest]
    for src in [*sources, root / "LICENSE-MIT", root / "LICENSE-APACHE", root / "docs/WINDOWS-ar.md"]:
        files.append(Path(shutil.copyfile(src, folder / src.name)))
    archive = folder.with_suffix(".zip")
    with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED) as z:
        for file in files:
            z.write(file, file.name)
    with zipfile.ZipFile(archive) as z:
        assert z.testzip() is None
        for src in sources:
            assert z.read(src.name) == src.read_bytes()
    print(archive.resolve())


def sign_and_package(binary_dir, output, tool, thumbprint, timestamp_url):
    with tempfile.TemporaryDirectory(prefix="arcsafe-sign-") as folder:
        staging = Path(folder)
        for name in BINARY_NAMES:
            shutil.copyfile(binary_dir / name, staging / name)
        for name in BINARY_NAMES:
            binary = staging / name
            try:
                subprocess.run(
                    [
                        tool, "sign", "/s", "My", "/sha1", thumbprint,
                        "/fd", "SHA256", "/tr", timestamp_url, "/td", "SHA256", binary,
                    ],
                    check=True,
                )
            except subprocess.CalledProcessError as error:
                raise RuntimeError(
                    f"SignTool could not sign and timestamp {name} (exit {error.returncode}). "
                    "Check the SignTool output above, the code-signing certificate and its "
                    "private key in Cert:\\CurrentUser\\My, and access to the timestamp server."
                ) from error
            try:
                subprocess.run([tool, "verify", "/pa", "/tw", binary], check=True)
            except subprocess.CalledProcessError as error:
                raise RuntimeError(
                    f"SignTool could not verify the Authenticode signature and timestamp "
                    f"of {name} (exit {error.returncode})."
                ) from error
        package(staging, output)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary_dir", type=Path, help="Cargo Release directory")
    parser.add_argument("output", type=Path, help="Portable package destination")
    parser.add_argument("--sign", action="store_true", help="Sign both executables before packaging")
    parser.add_argument(
        "--certificate-thumbprint", help=r"Certificate thumbprint in Cert:\CurrentUser\My"
    )
    parser.add_argument("--timestamp-url", help="RFC 3161 timestamp server URL")
    parser.add_argument("--signtool", type=Path, help="Path to signtool.exe if absent from PATH")
    args = parser.parse_args()

    if not args.sign:
        signing_options = (args.certificate_thumbprint, args.timestamp_url, args.signtool)
        if any(value is not None for value in signing_options):
            parser.error("Signing options require --sign.")
        package(args.binary_dir, args.output)
        return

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
    try:
        sign_and_package(
            args.binary_dir, args.output, Path(tool).resolve(), thumbprint, args.timestamp_url
        )
    except (OSError, RuntimeError) as error:
        parser.exit(1, f"Windows package failed: {error}\n")


if __name__ == "__main__":
    main()
