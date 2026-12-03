"""Package the two existing Release executables without rebuilding them."""

import hashlib
from pathlib import Path
import shutil
import sys
import zipfile


def package(binary_dir, output):
    root = Path(__file__).resolve().parents[2]
    folder = output / "ArcSafe-Windows-x64"
    folder.mkdir(parents=True, exist_ok=True)
    sources = [binary_dir / "arcsafe.exe", binary_dir / "arcsafe-gui.exe"]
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


if __name__ == "__main__":
    package(Path(sys.argv[1]), Path(sys.argv[2]))
