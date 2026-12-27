"""Exercise the portable Windows CLI on generated ZIPs in a temporary directory."""

import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import zipfile
import zlib

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "lab" / "ntfs"))
from oracle import prepare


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
    listing = json.loads(run(cli, "list", archive, "--json"))
    assert {entry["path"]: entry["bytes"] for entry in listing["entries"]} == {
        name: len(payload) for name, payload in files.items()
    }
    selected = archive.with_suffix(".selected")
    flags = ("-o", selected, "--select", "nested/")
    assert "Output bytes: 600" in run(cli, "plan", archive, *flags)
    assert "--select requires Safe mode" in run(
        cli, "extract", archive, *flags, "--mode", "max-space", "--yes", success=False
    )
    assert not selected.exists()
    run(cli, "extract", archive, *flags)
    assert (selected / "nested/second.txt").read_bytes() == files["nested/second.txt"]
    assert not (selected / "first.txt").exists()
    assert hashlib.sha256(archive.read_bytes()).digest() == digest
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
    plan = run(cli, "plan", *flags)
    assert "Accepted:" in plan and "Expected source allocation release:" in plan
    run(cli, "extract", *flags, success=False)
    assert archive.read_bytes() == original
    progress = run(cli, "extract", *flags, "--yes")
    assert "Available at preflight:" in progress and "Archive allocation released:" in progress
    checkpoint = cut_output.with_name(cut_output.name + ".arcsafe-journal")
    assert json.loads(run(cli, "status", checkpoint, "--verify-json"))["done"]
    published_space = run(cli, "status", checkpoint)
    assert f"Recorded logical bytes released: {len(original)}" in published_space
    assert "Recorded archive allocation released:" in published_space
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


def check_split_zip(cli, root, kind):
    folder = root / kind
    prepare(folder, kind)
    disks = kind.startswith("disk-")
    parts = ([folder / name for name in ("source.z01", "source.z02", "source.zip")]
             if disks else sorted(folder.glob("source.zip.*")))
    original = [path.read_bytes() for path in parts]
    expected = json.loads((folder / "manifest.json").read_text(encoding="utf-8"))["members"]
    selected = parts[1]
    safe = folder / "safe"
    for part in parts:
        assert "Archive volumes: 3" in run(cli, "inspect", part)
    run(cli, "extract", selected, "-o", safe)
    cut = folder / "cut"
    journal = folder / "cut.arcsafe-journal"
    args = (selected, "-o", cut, "--mode", "max-space")
    assert "Accepted:" in run(cli, "plan", *args)
    run(cli, "extract", *args, success=False)
    assert [path.read_bytes() for path in parts] == original
    assert not cut.exists() and not journal.exists()
    output = run(cli, "extract", *args, "--yes")
    released = next(line for line in output.splitlines() if line.startswith("Archive allocation released:"))
    assert int(released.split(": ", 1)[1].split()[0]) > 0, released
    assert json.loads(run(cli, "status", journal, "--verify-json"))["done"]
    run(cli, "resume", journal, "--yes")
    assert parts[0].stat().st_size == 0
    assert not any(path.exists() for path in parts[1:])
    for out in (safe, cut):
        for member in expected:
            assert hashlib.sha256((out / member["path"]).read_bytes()).hexdigest() == member["sha256"]
    print(f"{kind}: Safe, confirmation, NTFS release and verified journal passed")


def check_tar(cli, root):
    data = io.BytesIO()
    files = {"first.txt": b"first" * 4096, "nested/second.txt": b"second" * 4096}
    with tarfile.open(fileobj=data, mode="w", format=tarfile.USTAR_FORMAT) as tar:
        for name, payload in files.items():
            entry = tarfile.TarInfo(name)
            entry.size = len(payload)
            tar.addfile(entry, io.BytesIO(payload))
    archive = root / "ordinary.tar"
    archive.write_bytes(data.getvalue())
    output = root / "tar-out"
    flags = (archive, "-o", output, "--mode", "max-space")
    assert "Accepted:" in run(cli, "plan", *flags)
    run(cli, "extract", *flags, success=False)
    run(cli, "extract", *flags, "--verify-first", "--yes", success=False)
    assert archive.read_bytes() == data.getvalue() and not output.exists()
    run(cli, "extract", *flags, "--yes")
    assert archive.stat().st_size == 0
    for name, expected in files.items():
        assert (output / name).read_bytes() == expected

    extended = io.BytesIO()
    with tarfile.open(fileobj=extended, mode="w", format=tarfile.PAX_FORMAT) as tar:
        entry = tarfile.TarInfo("pax.txt")
        entry.pax_headers = {"comment": "extended header"}
        tar.addfile(entry)
    check_refusal(cli, root, "extended.tar", extended.getvalue())
    print("Plain TAR on NTFS, payload fingerprints and extended header refusal passed")


def check_max_space_shortfall(cli, root):
    archive = root / "space-shortfall.zip"
    output = root / "space-shortfall.out"
    limit = zipfile.ZIP64_LIMIT
    try:
        zipfile.ZIP64_LIMIT = 16
        with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as writer:
            writer.writestr("large.bin", b"0" * 4096)
    finally:
        zipfile.ZIP64_LIMIT = limit
    data = bytearray(archive.read_bytes())
    local_extra = 30 + int.from_bytes(data[26:28], "little")
    central = data.rindex(b"PK\x01\x02")
    central_extra = central + 46 + int.from_bytes(data[central + 28:central + 30], "little")
    # Change just the declared ZIP64 uncompressed length. Preflight must reject before decoding.
    for header in (local_extra, central_extra):
        assert data[header:header + 2] == b"\x01\x00"
        data[header + 4:header + 12] = (1 << 50).to_bytes(8, "little")
    archive.write_bytes(data)

    flags = (archive, "-o", output, "--mode", "max-space")
    # Automatic streaming checks the actual Deflate length before space planning.
    assert "Deflate stream length differs" in run(cli, "plan", *flags, success=False)
    assert archive.read_bytes() == data and not output.exists()
    flags += ("--eof-only",)
    report = run(cli, "plan", *flags)
    assert "Estimated peak additional bytes:" in report
    assert "Refused: Insufficient free space:" in report, report
    refused = run(cli, "extract", *flags, "--yes", success=False)
    assert "Insufficient free space:" in refused, refused
    assert archive.read_bytes() == data
    assert not output.exists() and not output.with_suffix(".out.arcsafe-journal").exists()
    print("ZIP64 Max-Space shortfall rejected before creating output or journal")


def check_keep_free(cli, root):
    archive = root / "keep-free.zip"
    output = root / "keep-free.out"
    payload = b"ArcSafe keep-free smoke test"
    with zipfile.ZipFile(archive, "w") as bundle:
        bundle.writestr("file.txt", payload)
    original = archive.read_bytes()
    flags = (archive, "-o", output)
    required = shutil.disk_usage(root).free + 64 * 1024**2
    if required <= 1024**4:
        report = run(cli, "plan", *flags, "--keep-free", str(required))
        assert f"Keep free: {required} bytes" in report, report
        assert "Refused: Insufficient free space:" in report, report
        run(cli, "extract", *flags, "--keep-free", str(required), success=False)
        assert not output.exists() and not output.with_suffix(".out.arcsafe-journal").exists()
        assert archive.read_bytes() == original
    run(cli, "extract", *flags, "--keep-free", "32MiB")
    assert (output / "file.txt").read_bytes() == payload
    assert archive.read_bytes() == original
    print("Safe keep-free budgeting and source preservation passed")


def check_source_checksums(cli, root):
    archive = root / "source checks.zip"
    payload = b"ArcSafe source checksum test" * 4096
    with zipfile.ZipFile(archive, "w") as bundle:
        bundle.writestr("file.txt", payload)
    original = archive.read_bytes()
    expected = hashlib.sha256(original).hexdigest()
    sfv = root / "source.sfv"
    sfv.write_text(f"; generated fixture\n{archive.name} {zlib.crc32(original):08X}\n", encoding="utf-8")
    sums = root / "SHA256SUMS.txt"
    sums.write_text(f"{expected} *{archive.name}\n", encoding="utf-8")
    safe = root / "checksum-safe"
    cut = root / "checksum-cut"
    journal = root / "checksum-cut.journal"
    assert "Source checksums verified: 1" in run(
        cli, "plan", archive, "-o", safe, "--sha256", expected
    )
    run(cli, "extract", archive, "-o", safe, "--checksum-file", sfv)
    assert (safe / "file.txt").read_bytes() == payload
    assert archive.read_bytes() == original
    flags = (archive, "-o", cut, "--mode", "max-space", "--yes", "--journal", journal)
    refused = subprocess.run(
        [cli, "extract", *flags, "--sha256", "0" * 64], capture_output=True, text=True
    )
    assert refused.returncode == 4, refused.stdout + refused.stderr
    assert not cut.exists() and not journal.exists() and archive.read_bytes() == original
    run(cli, "extract", *flags, "--checksum-file", sums)
    assert (cut / "file.txt").read_bytes() == payload
    assert archive.stat().st_size < len(original)
    assert json.loads(run(cli, "status", journal, "--verify-json"))["done"]
    print("SHA-256 and SFV preflight, Safe preservation, Max-Space refusal and verified release passed")


if __name__ == "__main__":
    cli = Path(sys.argv[1]).resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="arcsafe-cli-") as tmp:
        for zip64 in (False, True):
            check_zip(cli, Path(tmp), zip64)
        for kind in ("split-zip", "split-zip64", "disk-zip", "disk-zip64"):
            check_split_zip(cli, Path(tmp), kind)
        check_tar(cli, Path(tmp))
        check_max_space_shortfall(cli, Path(tmp))
        check_keep_free(cli, Path(tmp))
        check_source_checksums(cli, Path(tmp))
