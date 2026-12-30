"""Exercise sparse publication/recovery using only generated local NTFS fixtures."""

import argparse
import ctypes
from ctypes import wintypes
import hashlib
import io
import json
import msvcrt
from pathlib import Path
import platform
import shutil
import subprocess
import tarfile
import tempfile
import zipfile


ALIGNMENT = 1024 * 1024
PAYLOADS = {"first.bin": b"5" * (5 * ALIGNMENT), "second.bin": b"y" * (6 * ALIGNMENT)}
CHECKPOINTS = ("Published", "BeforeHole", "SparseMarked", "HoleZeroed", "HoleSynced", "HoleRecorded")


class StandardInfo(ctypes.Structure):
    _fields_ = [
        ("allocation", ctypes.c_int64),
        ("length", ctypes.c_int64),
        ("links", wintypes.DWORD),
        ("delete_pending", ctypes.c_ubyte),
        ("directory", ctypes.c_ubyte),
    ]


def allocation(path):
    query = ctypes.WinDLL("kernel32", use_last_error=True).GetFileInformationByHandleEx
    query.argtypes = [wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD]
    query.restype = wintypes.BOOL
    info = StandardInfo()
    with path.open("rb") as stream:
        if not query(msvcrt.get_osfhandle(stream.fileno()), 1, ctypes.byref(info), ctypes.sizeof(info)):
            raise ctypes.WinError(ctypes.get_last_error())
    return info.allocation


def digest(data):
    return hashlib.sha256(data).hexdigest()


def check_output_sizes(output, expected):
    actual = {p.relative_to(output).as_posix(): p.stat().st_size
              for p in output.rglob("*") if p.is_file()}
    assert actual == expected, (actual, expected)


def run(cli, *args):
    result = subprocess.run([cli, *args], capture_output=True, text=True)
    assert result.returncode == 0, result.stdout + result.stderr
    return result.stdout


def create(archive, kind):
    if kind == "tar":
        with tarfile.open(archive, "w", format=tarfile.USTAR_FORMAT) as bundle:
            for name, payload in PAYLOADS.items():
                entry = tarfile.TarInfo(name)
                entry.size = len(payload)
                bundle.addfile(entry, io.BytesIO(payload))
    else:
        previous = zipfile.ZIP64_LIMIT
        try:
            if kind == "zip64":
                zipfile.ZIP64_LIMIT = 16
            with zipfile.ZipFile(archive, "w", zipfile.ZIP_STORED) as bundle:
                for name, payload in PAYLOADS.items():
                    bundle.writestr(name, payload)
        finally:
            zipfile.ZIP64_LIMIT = previous
        assert (b"PK\x06\x06" in archive.read_bytes()) == (kind == "zip64")


def exercise(cli, root, kind, checkpoint):
    archive = root / ("generated.tar" if kind == "tar" else "generated.zip")
    output, journal = root / "out", root / "job.journal"
    create(archive, kind)
    original = archive.read_bytes()
    data_offset = original.index(PAYLOADS["second.bin"])
    start = (data_offset + ALIGNMENT - 1) // ALIGNMENT * ALIGNMENT
    end = (data_offset + len(PAYLOADS["second.bin"])) // ALIGNMENT * ALIGNMENT
    before = allocation(archive)
    free_before_hole = None
    with tempfile.TemporaryFile(mode="w+t", encoding="utf-8") as stderr:
        with subprocess.Popen(
            [cli, "extract", archive, "-o", output, "--journal", journal,
             "--mode", "max-space", "--hole-punch", "--yes", "--checkpoint-stdio"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=stderr, text=True,
        ) as worker:
            try:
                for line in worker.stdout:
                    if not line.startswith("CHECKPOINT "):
                        continue
                    _, index, point = line.split()
                    assert index == "1", line
                    if point == "BeforeHole":
                        free_before_hole = shutil.disk_usage(root).free
                    if point == checkpoint:
                        free_at_stop = shutil.disk_usage(root).free
                        worker.kill()
                        worker.wait(timeout=15)
                        break
                    worker.stdin.write("continue\n")
                    worker.stdin.flush()
                else:
                    stderr.seek(0)
                    raise AssertionError(f"Worker exited before {checkpoint}: {stderr.read()}")
            finally:
                if worker.poll() is None:
                    worker.kill()
                    worker.wait(timeout=15)

    retained = archive.read_bytes()
    after = allocation(archive)
    punched = checkpoint in ("HoleZeroed", "HoleSynced", "HoleRecorded")
    assert len(retained) == len(original)
    assert retained[:start] == original[:start] and retained[end:] == original[end:]
    assert retained[start:end] == (bytes(end - start) if punched else original[start:end])
    assert not punched or after < before, (before, after)
    published = digest((output / "second.bin").read_bytes())
    assert published == digest(PAYLOADS["second.bin"])
    journal_hash = digest(journal.read_bytes())
    status = json.loads(run(cli, "status", journal, "--verify-json"))
    assert status["sourceLength"] == len(original) and status["holePunch"]
    assert status["completed"] == int(checkpoint == "HoleRecorded")
    assert status["pending"] == (None if checkpoint == "HoleRecorded" else "Published")

    run(cli, "resume", journal, "--yes")
    final_status = json.loads(run(cli, "status", journal, "--verify-json"))
    assert final_status["done"] and archive.stat().st_size == len(original)
    check_output_sizes(output, {name: len(data) for name, data in PAYLOADS.items()})
    final_hashes = {name: digest((output / name).read_bytes()) for name in PAYLOADS}
    assert final_hashes == {name: digest(payload) for name, payload in PAYLOADS.items()}
    assert final_status["recordedAllocatedRelease"] == before - allocation(archive)
    return {
        "format": kind, "checkpoint": checkpoint, "original_sha256": digest(original),
        "source_sha256_after_kill": digest(retained), "unchanged_prefix_sha256": digest(retained[:start]),
        "unchanged_suffix_sha256": digest(retained[end:]), "source_length": len(original),
        "hole_start": start, "hole_end": end, "source_allocation_before": before,
        "source_allocation_after_kill": after, "allocation_released": before - after,
        "volume_free_before_hole": free_before_hole, "volume_free_at_stop": free_at_stop,
        "volume_free_delta": None if free_before_hole is None else free_at_stop - free_before_hole,
        "published_sha256": published, "journal_sha256_after_kill": journal_hash,
        "checkpoint_verified": status, "final_hashes": final_hashes, "final_status": final_status,
        "final_source_sha256": digest(archive.read_bytes()), "final_journal_sha256": digest(journal.read_bytes()),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("--report", type=Path)
    args = parser.parse_args()
    cli = args.cli.resolve(strict=True)
    cases = []
    for kind in ("zip", "zip64", "tar"):
        for checkpoint in CHECKPOINTS:
            with tempfile.TemporaryDirectory(prefix="arcsafe-sparse-") as folder:
                case = exercise(cli, Path(folder), kind, checkpoint)
                cases.append(case)
                print(f"{kind} {checkpoint}: source allocation released {case['allocation_released']} bytes; resume verified", flush=True)
    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps({"os": platform.platform(), "cli_sha256": digest(cli.read_bytes()),
            "method": "process termination; physical storage remains powered", "cases": cases}, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
