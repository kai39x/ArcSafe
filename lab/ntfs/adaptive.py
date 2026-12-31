"""Test adaptive estimates, grouped sparse recovery and disk space waiting on NTFS."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import queue
import re
import shutil
import subprocess
import tempfile
import threading
import time
import zipfile

from hole_punch import allocation, check_output_sizes, digest, run

MIB = 1024 * 1024


def hash_file(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def make_zip(path, entries):
    with zipfile.ZipFile(path, "w", zipfile.ZIP_STORED) as bundle:
        for name, payload in entries.items():
            bundle.writestr(name, payload)


def filler(path, size):
    assert 0 <= size <= 512 * MIB
    with path.open("wb") as stream:
        block = b"F" * MIB
        while size:
            count = min(size, MIB)
            stream.write(block[:count])
            size -= count
        stream.flush()
        os.fsync(stream.fileno())


def execute(command, on_line=lambda *_: False, allowed_exit_codes=(0,)):
    """Acknowledge controlled checkpoints, with a bounded wait and captured evidence."""
    lines = queue.Queue()
    log = []
    with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, text=True) as worker:
        def read(channel, stream):
            for line in stream:
                lines.put((channel, line.rstrip()))
            lines.put((channel, None))

        for channel in ("stdout", "stderr"):
            threading.Thread(target=read, args=(channel, getattr(worker, channel)),
                             daemon=True).start()
        ended = 0
        killed = False
        deadline = time.monotonic() + 120
        try:
            while ended < 2:
                remaining = deadline - time.monotonic()
                assert remaining > 0, "\n".join(log[-30:])
                try:
                    channel, line = lines.get(timeout=remaining)
                except queue.Empty as error:
                    raise AssertionError("Worker timed out:\n" + "\n".join(log[-30:])) from error
                if line is None:
                    ended += 1
                    continue
                log.append(line)
                if on_line(channel, line):
                    worker.kill()
                    killed = True
                elif not killed and channel == "stdout" and line.startswith("CHECKPOINT "):
                    worker.stdin.write("continue\n")
                    worker.stdin.flush()
            code = worker.wait(timeout=15)
            assert killed or code in allowed_exit_codes, "\n".join(log)
            return log, killed
        finally:
            if worker.poll() is None:
                worker.kill()
                worker.wait(timeout=15)


def status(cli, journal):
    return json.loads(run(cli, "status", journal, "--verify-json"))


def final_hashes(output, entries):
    check_output_sizes(output, {name: len(data) for name, data in entries.items()})
    actual = {name: hash_file(output / name) for name in entries}
    assert actual == {name: digest(data) for name, data in entries.items()}
    return actual


def adaptive_case(cli, root, resize):
    archive, output, journal = root / "generated.zip", root / "out", root / "job.journal"
    entries = {"data.bin": b"B" * (96 * MIB)}
    make_zip(archive, entries)
    original = archive.read_bytes()
    original_allocation = allocation(archive)
    plan = run(cli, "plan", archive, "-o", output, "--mode", "max-space", "--adaptive", "--details")
    assert "Adaptive strategy: Hole Punching" in plan, plan
    command = [cli, "extract", archive, "-o", output, "--journal", journal, "--mode",
               "max-space", "--adaptive", "--yes", "--checkpoint-stdio"]
    pressure = root / "generated-filler.bin"
    if resize:
        filler(pressure, 256 * MIB)
        floor = shutil.disk_usage(root).free - 80 * MIB
        assert 0 < floor < 1024**4
        command += ["--keep-free", str(floor)]
    measurements = {}

    def checkpoint(channel, line):
        if channel != "stdout":
            return False
        if line.endswith("StreamChunkReady") and "before" not in measurements:
            measurements["before"] = shutil.disk_usage(root).free
        if line.endswith("StreamChunkRecorded") and "after" not in measurements:
            measurements["after"] = shutil.disk_usage(root).free
            if resize:
                pressure.unlink()
        return not resize and line.endswith("StreamHoleZeroed")

    log, killed = execute(command, checkpoint)
    result = {"kind": "adaptive-resize" if resize else "adaptive-group-kill",
              "preflight": plan, "original_sha256": digest(original),
              "allocation_before": original_allocation, "log": log,
              "first_release_volume_free": measurements}
    if resize:
        batches = [(int(size), int(count)) for line in log
                   if (match := re.search(r"Adaptive batch: (\d+) decoded bytes across (\d+) checkpoints", line))
                   for size, count in [match.groups()]]
        assert not killed and batches[0][1] == 1 and any(count > 1 for _, count in batches), batches
        result["batches"] = batches
    else:
        assert killed
        checkpoint_state = status(cli, journal)
        assert checkpoint_state["streamPending"] and checkpoint_state["streamBatchEnd"] > 1
        staged = next(output.glob(".arcsafe-*/payload.part"))
        assert hash_file(staged) == digest(entries["data.bin"][:checkpoint_state["streamOutputBytes"]])
        retained = archive.read_bytes()
        data = original.index(entries["data.bin"][:MIB])
        start = (data + MIB - 1) // MIB * MIB
        end = (data + 16 * MIB) // MIB * MIB
        assert retained[:start] == original[:start] and retained[end:] == original[end:]
        assert retained[start:end] == bytes(end - start)
        result.update(checkpoint=checkpoint_state, journal_sha256_after_kill=hash_file(journal),
                      stage_sha256=hash_file(staged), retained_sha256=digest(retained),
                      allocation_after_kill=allocation(archive), hole=[start, end])
        assert result["allocation_after_kill"] < original_allocation
        run(cli, "resume", journal, "--yes")
    result["final_status"] = status(cli, journal)
    assert result["final_status"]["done"] and archive.stat().st_size == len(original)
    result["final_hashes"] = final_hashes(output, entries)
    result["final_journal_sha256"] = hash_file(journal)
    result["allocation_released"] = original_allocation - allocation(archive)
    assert result["allocation_released"] > 0
    return result


def split_case(cli, root):
    archive, output, journal = root / "generated.zip", root / "out", root / "job.journal"
    entries = {"first.bin": b"A" * (20 * MIB), "second.bin": b"Z" * (20 * MIB)}
    make_zip(archive, entries)
    original = archive.read_bytes()
    archive.unlink()
    parts = []
    size = 7 * MIB + 123
    for index, start in enumerate(range(0, len(original), size), 1):
        part = root / f"generated.zip.{index:03}"
        part.write_bytes(original[start:start + size])
        parts.append(part)
    original_allocation = sum(allocation(part) for part in parts)
    safe = run(cli, "plan", parts[1], "-o", output, "--mode", "safe", "--details")
    adaptive = run(cli, "plan", parts[1], "-o", output, "--mode", "max-space", "--adaptive", "--details")
    assert "Adaptive strategy: Truncation" in adaptive, adaptive
    safe_peak = int(re.search(r"Estimated peak additional bytes: (\d+)", safe)[1])
    adaptive_peak = int(re.search(r"Estimated peak additional bytes: (\d+)", adaptive)[1])
    assert adaptive_peak < safe_peak, (safe, adaptive)
    command = [cli, "extract", parts[1], "-o", output, "--journal", journal, "--mode",
               "max-space", "--adaptive", "--yes", "--checkpoint-stdio"]
    log, killed = execute(command, lambda channel, line: channel == "stdout" and line.endswith("CutSynced"))
    assert killed
    checkpoint_state = status(cli, journal)
    remaining = b"".join(part.read_bytes() for part in parts if part.exists())
    assert remaining == original[:len(remaining)]
    released = original_allocation - sum(allocation(part) for part in parts if part.exists())
    assert released > 0
    evidence = {"kind": "split-truncation", "parts": len(parts), "safe_peak": safe_peak,
                "adaptive_peak": adaptive_peak, "preflight": adaptive, "checkpoint": checkpoint_state,
                "allocation_released_after_first_cut": released, "log": log,
                "original_sha256": digest(original), "retained_sha256": digest(remaining),
                "published_sha256": hash_file(output / "second.bin"),
                "journal_sha256_after_kill": hash_file(journal)}
    assert evidence["published_sha256"] == digest(entries["second.bin"])
    run(cli, "resume", journal, "--yes")
    evidence["final_hashes"] = final_hashes(output, entries)
    evidence["final_status"] = status(cli, journal)
    assert evidence["final_status"]["done"]
    evidence["final_journal_sha256"] = hash_file(journal)
    return evidence


def wait_case(cli, root):
    archive, output, journal = root / "generated.zip", root / "out", root / "job.journal"
    entries = {"file.bin": b"S" * (16 * MIB)}
    make_zip(archive, entries)
    source_hash = hash_file(archive)
    pressure = root / "generated-filler.bin"
    filler(pressure, 96 * MIB)
    free_before = shutil.disk_usage(root).free
    floor = free_before - 8 * MIB
    assert 0 < floor < 1024**4
    observations = {}

    def waiting(channel, line):
        if channel == "stderr" and line.startswith("Waiting for disk space") and pressure.exists():
            observations["free_during_wait"] = shutil.disk_usage(root).free
            pressure.unlink()
            observations["free_after_removal"] = shutil.disk_usage(root).free
        return False

    log, killed = execute([cli, "extract", archive, "-o", output, "--journal", journal,
                           "--wait-for-space", "--keep-free", str(floor)], waiting)
    assert not killed and observations and any("Disk-space retry" in line for line in log), log
    assert source_hash == hash_file(archive)
    state = status(cli, journal)
    assert state["done"]
    return {"kind": "safe-wait", "keep_free": floor, "measurements": observations,
            "source_sha256": source_hash, "final_hashes": final_hashes(output, entries),
            "final_status": state, "final_journal_sha256": hash_file(journal), "log": log}


def runtime_wait_case(cli, root):
    archive, output, journal = root / "generated.zip", root / "out", root / "job.journal"
    entries = {"first.bin": b"A" * (16 * MIB), "second.bin": b"Z" * (16 * MIB)}
    make_zip(archive, entries)
    original = hash_file(archive)
    floor = shutil.disk_usage(root).free - 192 * MIB
    assert 0 < floor < 1024**4
    pressure = root / "generated-filler.bin"
    observations = {}

    def waiting(channel, line):
        if channel == "stdout" and line == "CHECKPOINT 1 CutRecorded" and "pressure" not in observations:
            amount = shutil.disk_usage(root).free - floor - 4 * MIB
            assert amount > 0
            filler(pressure, amount)
            observations["pressure"] = allocation(pressure)
            assert hash_file(output / "second.bin") == digest(entries["second.bin"])
        if channel == "stderr" and line.startswith("Waiting for disk space") and pressure.exists():
            observations["free_during_wait"] = shutil.disk_usage(root).free
            pressure.unlink()
            observations["free_after_removal"] = shutil.disk_usage(root).free
        elif channel == "stderr" and line.startswith("Waiting for disk space"):
            assert "free_after_removal" in observations, line
        return False

    log, killed = execute([cli, "extract", archive, "-o", output, "--journal", journal,
                           "--mode", "max-space", "--yes", "--adaptive", "--wait-for-space",
                           "--keep-free", str(floor), "--checkpoint-stdio"], waiting)
    assert not killed and "free_after_removal" in observations, log
    assert sum(line.startswith("Journal:") for line in log) >= 2, log
    state = status(cli, journal)
    assert state["done"]
    return {"kind": "max-space-runtime-wait", "keep_free": floor, "measurements": observations,
            "original_sha256": original, "final_source_sha256": hash_file(archive),
            "final_hashes": final_hashes(output, entries), "final_status": state,
            "final_journal_sha256": hash_file(journal), "log": log}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("--report", type=Path)
    parser.add_argument("--quick", action="store_true", help="Skip variable drive-pressure experiments")
    args = parser.parse_args()
    cli = args.cli.resolve(strict=True)
    operations = [lambda root: adaptive_case(cli, root, False), lambda root: split_case(cli, root)]
    if not args.quick:
        operations += [lambda root: adaptive_case(cli, root, True), lambda root: wait_case(cli, root),
                       lambda root: runtime_wait_case(cli, root)]
    results = []
    for operation in operations:
        with tempfile.TemporaryDirectory(prefix="arcsafe-adaptive-") as folder:
            case = operation(Path(folder))
            results.append(case)
            print(f"{case['kind']}: verified", flush=True)
    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps({"os": platform.platform(), "cli_sha256": hash_file(cli),
            "method": "process termination and actual allocation; reserved free-space floor",
            "cases": results}, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
