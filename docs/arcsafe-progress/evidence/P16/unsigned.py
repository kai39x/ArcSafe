"""Windows-only P16 check. Use trusted local builds. Never launch the MSI."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import zipfile

ROOT = Path(__file__).resolve().parents[4]
sys.path.insert(0, str(ROOT / ".github/scripts"))
from windows_distribution_smoke import check_safe


def sha256(file):
    return hashlib.sha256(file.read_bytes()).hexdigest()


def check_manifest(data, hashes):
    expected = sorted(f"{value}  {name}" for name, value in hashes.items())
    assert sorted(data.decode("ascii").splitlines()) == expected


def check(binary_dir, wix, work):
    names = {"arcsafe.exe": "ArcSafeCli", "arcsafe-gui.exe": "ArcSafeGui"}
    original = {name: sha256(binary_dir / name) for name in names}
    env = dict(os.environ, TEMP=str(work), TMP=str(work))
    output = work / "package"
    subprocess.run([
        sys.executable, ROOT / ".github/scripts/package_windows.py", binary_dir, output,
        "--installer", "--wix", wix,
    ], check=True, env=env, stdout=subprocess.PIPE)
    msi = output / "ArcSafe-Windows-x64.msi"
    archive = msi.with_suffix(".zip")
    hashes = {file.name: sha256(file) for file in (msi, archive)}
    hashes.update(original)
    check_manifest((output / "SHA256SUMS.txt").read_bytes(), hashes)
    files = work / "files"
    subprocess.run([wix, "msi", "decompile", msi, "-x", files,
                    "-o", work / "inspection.wxs"], check=True, env=env, stdout=subprocess.PIPE)
    portable = work / "portable"
    portable.mkdir()
    with zipfile.ZipFile(archive) as bundle:
        assert bundle.testzip() is None
        check_manifest(bundle.read("SHA256SUMS.txt"), original)
        for name, file_id in names.items():
            (portable / name).write_bytes(bundle.read(name))
            embedded, = files.rglob(file_id)
            for file in (portable / name, output / name, embedded, binary_dir / name):
                assert sha256(file) == original[name], name
    check_safe(portable / "arcsafe.exe", work / "safe sample")
    return {"sign_option": False, "installed": False, "sha256": hashes,
            "both_manifests_match": True, "msi_zip_standalone_match_inputs": True,
            "portable_safe_output_and_source_match": True}


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Enable Python assertions for this check.")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary_dir", type=Path)
    parser.add_argument("wix", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(dir=ROOT / "target", prefix="p16-") as folder:
        result = check(args.binary_dir.resolve(), args.wix.resolve(), Path(folder))
    print(json.dumps(result, indent=2))
