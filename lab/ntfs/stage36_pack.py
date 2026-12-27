"""Validate Max-Space Pack process interruptions with generated NTFS fixtures."""

import argparse
import ctypes
import hashlib
import json
import msvcrt
import os
from pathlib import Path
import queue
import random
import shutil
import subprocess
import tempfile
import threading


class FileStandardInfo(ctypes.Structure):
    _fields_ = [
        ("allocation", ctypes.c_int64), ("eof", ctypes.c_int64),
        ("links", ctypes.c_uint32), ("delete_pending", ctypes.c_byte),
        ("directory", ctypes.c_byte),
    ]


def allocation(path):
    with path.open("rb") as source:
        info = FileStandardInfo()
        handle = ctypes.c_void_p(msvcrt.get_osfhandle(source.fileno()))
        if not ctypes.windll.kernel32.GetFileInformationByHandleEx(
            handle, 1, ctypes.byref(info), ctypes.sizeof(info)
        ):
            raise ctypes.WinError()
        return info.allocation


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def run(cli, *args, success=True):
    result = subprocess.run([str(cli), "pack-max", *map(str, args)], capture_output=True, timeout=90)
    assert (result.returncode == 0) == success, (args, result.returncode, result.stderr)
    return result


def interrupt(cli, args, boundary, *, kill):
    seen = []
    with subprocess.Popen([str(cli), "pack-max", *map(str, args), "--checkpoint-stdio"],
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          text=True, encoding="utf-8") as worker:
        reads = queue.Queue()

        def read_checkpoints():
            for line in worker.stdout:
                reads.put(line.rstrip())
            reads.put(None)

        threading.Thread(target=read_checkpoints, daemon=True).start()
        try:
            while (line := reads.get(timeout=45)) is not None:
                seen.append(line)
                if line == f"PACK {boundary}":
                    if kill:
                        worker.kill()
                    else:
                        worker.stdin.write("stop\n")
                        worker.stdin.flush()
                    worker.wait(timeout=15)
                    return seen
                if line.startswith("PACK "):
                    worker.stdin.write("continue\n")
                    worker.stdin.flush()
            raise AssertionError((boundary, seen, worker.stderr.read()))
        finally:
            if worker.poll() is None:
                worker.kill()


def make_inputs(root):
    first, second, third = (root / name for name in ["first.txt", "second.txt", "third.txt"])
    for index, path in enumerate((first, second, third), 1):
        with path.open("wb") as stream:
            stream.write(bytes([65 + index]) * (2 << 20))
            stream.flush()
            os.fsync(stream.fileno())
    return [first, second, third]


def checkpoint_case(cli, root, boundary, kill):
    root.mkdir()
    originals = make_inputs(root)
    source_hashes = {path.name: digest(path) for path in originals}
    timestamps = {
        path.name: (path.stat().st_birthtime_ns, path.stat().st_mtime_ns)
        for path in originals
    }
    original_allocation = sum(map(allocation, originals))
    initial_free = shutil.disk_usage(root).free
    job = root / "job"
    args = ["start", *originals, "--job", job, "--batch-size", "4MiB", "--yes"]
    seen = interrupt(cli, args, boundary, kill=kill)
    present = [path.name for path in originals if path.exists()]
    if boundary in ("Planned", "Staged", "Named", "Authorized"):
        assert present == list(source_hashes)
    elif boundary == "Unlinked":
        assert present == ["second.txt", "third.txt"]
    else:
        assert present == ["third.txt"]
    for path in originals:
        if path.exists():
            assert digest(path) == source_hashes[path.name]
    checkpoint = json.loads(run(cli, "status", job).stdout)
    if boundary == "Unlinked":
        early = root / "early-restore"
        run(cli, "restore", job, "-o", early)
        assert {path.name: digest(path) for path in early.iterdir()} == {
            key: source_hashes[key] for key in ("first.txt", "second.txt")
        }
        for path in early.iterdir():
            path.unlink()
        early.rmdir()
    final = json.loads(run(cli, "resume", job, "--yes").stdout)
    assert final == {"total_batches": 2, "completed_batches": 2, "archived_files": 3, "skipped_batches": 0}
    assert not any(path.exists() for path in originals)
    final_free = shutil.disk_usage(root).free
    volumes = {path.name: {"sha256": digest(path), "allocation": allocation(path)}
               for path in sorted(job.glob("batch-*.zip"))}
    archived_allocation = sum(part["allocation"] for part in volumes.values())
    assert archived_allocation < original_allocation
    restored = root / "restored"
    run(cli, "restore", job, "-o", restored)
    assert {path.name: digest(path) for path in restored.iterdir()} == source_hashes
    assert {path.name: (path.stat().st_birthtime_ns, path.stat().st_mtime_ns)
            for path in restored.iterdir()} == timestamps
    run(cli, "restore", job, "-o", restored, success=False)
    assert {path.name: digest(path) for path in job.glob("batch-*.zip")} == {
        name: stats["sha256"] for name, stats in volumes.items()
    }
    return {
        "boundary": boundary, "interruption": "process kill" if kill else "cooperative pause",
        "result": "PASS", "before_stop": seen, "originals_after_stop": present,
        "checkpoint": checkpoint, "final": final, "sources_sha256": source_hashes,
        "restore_timestamps_match": True, "existing_restore_rejected": True,
        "volumes": volumes, "source_allocation": original_allocation,
        "archive_allocation": archived_allocation, "observed_volume_free_delta": final_free - initial_free,
    }


def refusal_cases(cli, root):
    root.mkdir()
    first, second, third = originals = make_inputs(root)
    initial = {path: digest(path) for path in originals}
    job = root / "job"
    args = ["start", *originals, "--job", job, "--batch-size", "4MiB"]
    run(cli, *args, success=False)
    assert not job.exists()
    alias = root / "linked.txt"
    os.link(first, alias)
    run(cli, *args, "--yes", success=False)
    assert not job.exists()
    alias.unlink()
    with open(f"{first}:extra", "wb") as stream:
        stream.write(b"named stream")
    run(cli, *args, "--yes", success=False)
    assert not job.exists()
    os.remove(f"{first}:extra")

    interrupt(cli, [*args, "--yes"], "Authorized", kill=False)
    archive = job / "batch-00001.zip"
    contents = archive.read_bytes()
    archive.write_bytes(contents[:-1] + bytes([contents[-1] ^ 1]))
    run(cli, "resume", job, "--yes", success=False)
    run(cli, "restore", job, "-o", root / "invalid-restore", success=False)
    assert not (root / "invalid-restore").exists()
    assert all(digest(path) == initial[path] for path in originals)
    archive.write_bytes(contents)
    ready = job / "batch-00001.authorized"
    frame = ready.read_bytes()
    ready.write_bytes(frame[:-1])
    run(cli, "resume", job, "--yes", success=False)
    assert all(digest(path) == initial[path] for path in originals)
    ready.write_bytes(frame)

    # A replacement with identical bytes must still be refused by file identity.
    renamed = first.with_suffix(".replacement")
    first.rename(renamed)
    first.write_bytes(renamed.read_bytes())
    assert digest(first) == initial[first]
    run(cli, "resume", job, "--yes", success=False)
    assert all(digest(path) == initial[path] for path in originals)
    assert third.exists() and second.exists()
    return ["missing consent", "hard link", "alternate stream", "modified batch",
            "invalid journal frame", "same-content replacement"]


def incompressible_case(cli, root):
    root.mkdir()
    source = root / "random.bin"
    source.write_bytes(random.Random(36).randbytes(1 << 20))
    before = digest(source)
    job = root / "job"
    result = json.loads(run(cli, "start", source, "--job", job, "--yes").stdout)
    assert result["skipped_batches"] == 1 and digest(source) == before
    assert not list(job.glob("*.zip"))
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("scratch_parent", type=Path)
    parser.add_argument("report", type=Path)
    args = parser.parse_args()
    cli = args.cli.resolve()
    with tempfile.TemporaryDirectory(prefix="stage36-process-", dir=args.scratch_parent) as scratch:
        root = Path(scratch).resolve()
        boundaries = ["Planned", "Staged", "Named", "Authorized", "Unlinked", "SourceSynced", "Recorded"]
        cases = [checkpoint_case(cli, root / point, point, True) for point in boundaries]
        cases.append(checkpoint_case(cli, root / "pause", "Unlinked", False))
        refusals = refusal_cases(cli, root / "refusals")
        skipped = incompressible_case(cli, root / "incompressible")
    report = {"result": "PASS", "cli_sha256": digest(cli), "checkpoint_cases": cases,
              "refusals": refusals, "incompressible": skipped}
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"{len(cases)} interrupted jobs, {len(refusals)} refusal cases, one allocation skip")


if __name__ == "__main__":
    main()
