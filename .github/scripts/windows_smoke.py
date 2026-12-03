"""Exercise the portable Windows CLI on generated ZIPs in a temporary directory."""

import hashlib
import io
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tarfile
import tempfile
import zipfile


def run(cli, *args, success=True):
    result = subprocess.run([cli, *args], capture_output=True, text=True)
    output = result.stdout + result.stderr
    assert (result.returncode == 0) == success, output
    return output


def check_zip(cli, root, zip64):
    archive = root / ("forced-zip64.zip" if zip64 else "stored.zip")
    output = archive.with_suffix(".out")
    journal = output.with_suffix(".out.arcsafe-journal")
    files = {"first.txt": b"first stored payload", "nested/second.txt": b"second" * 100}
    # Exercise 64-bit size fields and the ZIP64 end record with a small fixture.
    limit = zipfile.ZIP64_LIMIT
    try:
        if zip64:
            zipfile.ZIP64_LIMIT = 16
        method = zipfile.ZIP_DEFLATED if zip64 else zipfile.ZIP_STORED
        with zipfile.ZipFile(archive, "w", method) as writer:
            for name, payload in files.items():
                writer.writestr(name, payload)
    finally:
        zipfile.ZIP64_LIMIT = limit
    original = archive.read_bytes()
    assert (b"PK\x06\x06" in original) == zip64
    digest = hashlib.sha256(original).digest()
    archive.chmod(stat.S_IREAD)
    try:
        assert "Format: ZIP" in run(cli, "inspect", archive)
        assert "Accepted:" in run(cli, "plan", archive, "-o", output)
        assert "Refused:" in run(cli, "plan", archive, "-o", output, "--mode", "max-space")
        run(cli, "extract", archive, "-o", output, "--mode", "max-space", "--yes", success=False)
        assert not journal.exists() and not output.exists()
        run(cli, "extract", archive, "-o", output)
        assert "Finished: true" in run(cli, "status", journal)
        run(cli, "resume", journal)
        for name, payload in files.items():
            assert (output / name).read_bytes() == payload
        assert hashlib.sha256(archive.read_bytes()).digest() == digest
    finally:
        archive.chmod(stat.S_IREAD | stat.S_IWRITE)
    cut_output = root / (archive.stem + "-max")
    flags = (archive, "-o", cut_output, "--mode", "max-space")
    link = archive.with_suffix(".hardlink")
    os.link(archive, link)
    try:
        assert "multiple hard links" in run(cli, "plan", *flags)
        run(cli, "extract", *flags, "--yes", success=False)
        assert archive.read_bytes() == original
    finally:
        link.unlink()
    assert "Accepted:" in run(cli, "plan", *flags)
    run(cli, "extract", *flags, success=False)
    assert archive.read_bytes() == original
    run(cli, "extract", *flags, "--yes")
    checkpoint = cut_output.with_name(cut_output.name + ".arcsafe-journal")
    assert json.loads(run(cli, "status", checkpoint, "--verify-json"))["done"]
    run(cli, "resume", checkpoint, "--yes")
    assert archive.stat().st_size == 0
    assert all((cut_output / name).read_bytes() == data for name, data in files.items())
    if not zip64:
        damaged = original.replace(files["first.txt"], b"X" + files["first.txt"][1:], 1)
        assert damaged != original
        bad = root / "bad-crc.zip"
        bad.write_bytes(damaged)
        dest = root / "crc-out"
        failure = run(cli, "extract", bad, "-o", dest, success=False)
        assert "crc" in failure.lower() or "checksum" in failure.lower(), failure
        assert not (dest / "first.txt").exists()
        assert bad.read_bytes() == damaged
        # Damage the highest-offset entry so its CRC must fail before the first cut.
        damaged_last = original.replace(files["nested/second.txt"], b"X" + files["nested/second.txt"][1:], 1)
        assert damaged_last != original
        bad.write_bytes(damaged_last)
        bad_output = root / "max-bad-crc"
        failure = run(cli, "extract", bad, "-o", bad_output, "--mode", "max-space", "--yes", success=False)
        assert "crc" in failure.lower() or "checksum" in failure.lower(), failure
        assert bad.read_bytes() == damaged_last
        assert not (bad_output / "nested/second.txt").exists()
    else:
        # The locator still describes one disk. Contradict it in the ZIP64 end record.
        split = bytearray(original)
        end = split.rindex(b"PK\x06\x06")
        split[end + 16:end + 20] = (1).to_bytes(4, "little")
        check_refusal(cli, root, "split.zip", split)
    print(f"{archive.name}: Safe, NTFS Max-Space, refusal checks and resume passed")


def check_refusal(cli, root, name, data):
    src = root / name
    dest = src.with_suffix(".refused")
    src.write_bytes(data)
    run(cli, "extract", src, "-o", dest, "--mode", "max-space", "--yes", success=False)
    assert src.read_bytes() == data and not dest.exists()
    assert not dest.with_suffix(".refused.arcsafe-journal").exists()


def check_tar_refusal(cli, root):
    data = io.BytesIO()
    with tarfile.open(fileobj=data, mode="w") as tar:
        entry = tarfile.TarInfo("entry")
        entry.size = 1
        tar.addfile(entry, io.BytesIO(b"x"))
    check_refusal(cli, root, "ordinary.tar", data.getvalue())


if __name__ == "__main__":
    cli = Path(sys.argv[1]).resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="arcsafe-cli-") as tmp:
        for zip64 in (False, True):
            check_zip(cli, Path(tmp), zip64)
        check_tar_refusal(cli, Path(tmp))
