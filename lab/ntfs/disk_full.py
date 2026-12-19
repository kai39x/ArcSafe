"""Actual disk-full recovery on a dedicated disposable NTFS lab volume only."""

import argparse
import ctypes
from ctypes import wintypes
import errno
import json
import os
from pathlib import Path
import shutil
import tempfile

from adaptive import execute, hash_file, status
from hole_punch import allocation, run
from verification import make_reference, output_hashes, source_hashes

MIB = 1024 * 1024


def verify_volume(root):
    root = root.resolve(strict=True)
    assert root == Path(root.anchor) and root.drive.upper() != os.environ["SystemDrive"].upper()
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    query = kernel.GetVolumeInformationW
    query.argtypes = [wintypes.LPCWSTR, wintypes.LPWSTR, wintypes.DWORD,
                      ctypes.POINTER(wintypes.DWORD), ctypes.POINTER(wintypes.DWORD),
                      ctypes.POINTER(wintypes.DWORD), wintypes.LPWSTR, wintypes.DWORD]
    query.restype = wintypes.BOOL
    label, filesystem = ctypes.create_unicode_buffer(261), ctypes.create_unicode_buffer(261)
    if not query(str(root), label, len(label), None, None, None, filesystem, len(filesystem)):
        raise ctypes.WinError(ctypes.get_last_error())
    usage = shutil.disk_usage(root)
    assert label.value == "ArcSafeFullLab" and filesystem.value == "NTFS"
    assert 512 * MIB <= usage.total <= 2 * 1024 * MIB, usage
    assert usage.free >= usage.total * 0.8, "Use a fresh disposable volume"
    return root


def fill_until_full(path, volume):
    block = b"F" * MIB
    try:
        with path.open("xb", buffering=0) as stream:
            while True:
                stream.write(block)
    except OSError as error:
        if error.errno != errno.ENOSPC and getattr(error, "winerror", None) not in (39, 112):
            raise
        first_error = str(error)
    # A final sub-cluster write distinguishes a partial-block refusal from
    # actual full capacity without relying on a keep-free estimate.
    with path.open("ab", buffering=0) as stream:
        while True:
            try:
                stream.write(b"Z" * 4096)
            except OSError as error:
                if error.errno != errno.ENOSPC and getattr(error, "winerror", None) not in (39, 112):
                    raise
                break
        os.fsync(stream.fileno())
    return {"os_error": first_error, "free": shutil.disk_usage(volume).free,
            "filler_allocation": allocation(path)}


def exercise(cli, volume, phase):
    with (
        tempfile.TemporaryDirectory(prefix="arcsafe-full-reference-") as reference_dir,
        tempfile.TemporaryDirectory(prefix="arcsafe-full-", dir=volume) as work,
    ):
        paths, expected, flags = make_reference(Path(reference_dir), phase)
        root = Path(work)
        parts = [Path(shutil.copyfile(path, root / path.name)) for path in paths]
        selected = parts[1] if len(parts) > 1 else parts[0]
        initial = source_hashes(parts)
        output, journal, pressure = root / "out", root / "job.journal", root / "pressure.bin"
        point = "StageWriting" if phase in (23, 25) else "StreamBatchWriting"
        seen = 0
        observations = {}
        command = [cli, "extract", selected, "-o", output, "--journal", journal,
                   "--mode", "max-space", *flags, "--yes", "--checkpoint-stdio"]
        if phase == 26:
            command.append("--wait-for-space")

        def checkpoint(channel, line):
            nonlocal seen
            if channel == "stdout" and line.endswith(point):
                seen += 1
                if seen == 2:
                    observations.update(fill_until_full(pressure, volume))
            if channel == "stderr" and line.startswith("Waiting for disk space") and pressure.exists():
                assert phase == 26
                observations["waiting"] = line
                pressure.unlink()
                observations["free_after_removal"] = shutil.disk_usage(volume).free
            return False

        try:
            log, killed = execute(command, checkpoint, allowed_exit_codes=(0,) if phase == 26 else (3,))
            assert not killed and "os_error" in observations
            if phase != 26:
                assert pressure.exists() and observations["free"] < MIB
                pressure.unlink()
                observations["free_after_removal"] = shutil.disk_usage(volume).free
                observations["checkpoint"] = status(cli, journal)
                assert not observations["checkpoint"]["done"]
                assert observations["checkpoint"]["recordedHoleBytes"] > 0
                observations["source_at_failure"] = source_hashes(parts)
                observations["journal_at_failure"] = hash_file(journal)
                run(cli, "resume", journal, "--yes")
            else:
                assert "waiting" in observations
            state = status(cli, journal)
            assert state["done"] and output_hashes(output, expected) == expected
            return {"phase": phase, "source_before": initial, "measurements": observations,
                    "final_status": state, "final_hashes": expected, "final_source": source_hashes(parts),
                    "final_journal_sha256": hash_file(journal), "log": log}
        finally:
            if pressure.exists():
                pressure.unlink()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("--volume", type=Path, required=True, help="Fresh 512–2048 MiB NTFS ArcSafeFullLab volume")
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    volume = verify_volume(args.volume)
    cli = args.cli.resolve(strict=True)
    cases = []
    for phase in range(23, 27):
        cases.append(exercise(cli, volume, phase))
        args.report.write_text(json.dumps({"cli_sha256": hash_file(cli), "cases": cases}, indent=2) + "\n")
        print(f"phase {phase}: actual disk full and resume verified", flush=True)


if __name__ == "__main__":
    main()
