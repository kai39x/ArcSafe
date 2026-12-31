"""Real 7-Zip Solid fixtures and Release process-kill recovery on local NTFS."""

import argparse
import hashlib
import json
from pathlib import Path
import platform
import random
import shutil
import subprocess
import tempfile

from hole_punch import allocation, check_output_sizes, run

MIB = 1024 * 1024
NAMES = ("a.bin", "b.bin", "c.bin")
POINTS = ("BlockMemberPublished", "SolidReady", "SolidSparseMarked", "SolidPartZeroed", "SolidSynced", "SolidRecorded")


def digest(data):
    return hashlib.sha256(data).hexdigest()


def fixture(seven, root, restart):
    rng = random.Random(20261225)
    expected = {}
    for name in NAMES:
        data = bytearray()
        for _ in range(96):
            block = rng.randbytes(32768)
            data.extend(block + block)
        (root / name).write_bytes(data)
        expected[name] = digest(data)
    archive = root / ("restarts.7z" if restart else "fallback.7z")
    method = "-m0=LZMA2:d=1m:c=6m" if restart else "-m0=LZMA2:d=1m"
    command = [seven, "a", "-t7z", method, "-mx=1", "-mmt=2" if restart else "-mmt=1", "-ms=on", "-mhc=off", archive, *NAMES]
    created = subprocess.run(command, cwd=root, text=True, capture_output=True)
    assert created.returncode == 0, created.stdout + created.stderr
    tested = subprocess.run([seven, "t", archive], text=True, capture_output=True)
    assert tested.returncode == 0 and "Everything is Ok" in tested.stdout, tested.stdout + tested.stderr
    return archive.read_bytes(), expected


def journal_plan(journal):
    with journal.open("rb") as stream:
        assert stream.read(9) == b"ARCSAFE\x0c\n"
        return json.loads(stream.read(int.from_bytes(stream.read(4), "little")))


def exercise(cli, root, original, hashes, sizes, split, restart, point):
    paths = []
    if split:
        part_size = 2 * MIB + 31
        for i, at in enumerate(range(0, len(original), part_size), 1):
            part = root / f"sample.7z.{i:03}"
            part.write_bytes(original[at:at + part_size])
            paths.append(part)
        selected = paths[1]
    else:
        selected = root / "sample.7z"
        selected.write_bytes(original)
        paths.append(selected)
    lengths = [path.stat().st_size for path in paths]
    allocation_before = sum(map(allocation, paths))
    output, journal = root / "out", root / "job.journal"
    free_before = None
    with tempfile.TemporaryFile(mode="w+t", encoding="utf-8") as errors:
        with subprocess.Popen([cli, "extract", selected, "-o", output, "--journal", journal, "--mode", "max-space", "--stream", "--yes", "--checkpoint-stdio"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=errors, text=True) as child:
            try:
                for line in child.stdout:
                    if not line.startswith("CHECKPOINT "):
                        continue
                    _, _, name = line.split()
                    if name == "SolidReady":
                        free_before = shutil.disk_usage(root).free
                    if name == point:
                        free_at_stop = shutil.disk_usage(root).free
                        child.kill()
                        child.wait(timeout=15)
                        break
                    child.stdin.write("continue\n")
                    child.stdin.flush()
                else:
                    errors.seek(0)
                    raise AssertionError(f"Worker ended before {point}: {errors.read()}")
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait(timeout=15)
    plan = journal_plan(journal)
    segments = plan["solid_segments"]
    assert len(segments) == (3 if restart else 1), segments
    assert all(bool(segment["hashes"]) == restart for segment in segments)
    first = segments[0]
    holes = first["holes"]
    assert holes and (not split or len(holes) > 1), holes
    joined = b"".join(path.read_bytes() for path in paths)
    expected = bytearray(original)
    punched = holes if point in ("SolidSynced", "SolidRecorded") else holes[:1] if point == "SolidPartZeroed" else []
    for start, end in punched:
        expected[start:end] = bytes(end - start)
    assert joined == expected and [path.stat().st_size for path in paths] == lengths
    allocation_after = sum(map(allocation, paths))
    assert not punched or allocation_after < allocation_before
    status = json.loads(run(cli, "status", journal, "--verify-json"))
    completed = 1 if restart or point == "BlockMemberPublished" else 3
    assert status["completed"] == completed
    assert status["solidSegments"] == int(point == "SolidRecorded")
    assert status["solidPending"] == (point not in ("BlockMemberPublished", "SolidRecorded"))
    published = {name: digest((output / name).read_bytes()) for name in NAMES[:completed]}
    assert published == {name: hashes[name] for name in published}
    journal_bytes = journal.read_bytes()
    tamper_refused = False
    if split and restart and point == "SolidPartZeroed":
        missing = paths[-1]
        hidden = root / "temporary.missing"
        missing.rename(hidden)
        assert subprocess.run([cli, "resume", journal, "--yes"], capture_output=True).returncode != 0
        hidden.rename(missing)
        for target in (output / "a.bin", paths[-1]):
            with target.open("r+b") as file:
                saved = file.read(1)
                file.seek(0)
                file.write(bytes([saved[0] ^ 1]))
            assert subprocess.run([cli, "resume", journal, "--yes"], capture_output=True).returncode != 0
            assert journal.read_bytes() == journal_bytes
            with target.open("r+b") as file:
                file.write(saved)
        assert b"".join(path.read_bytes() for path in paths) == joined
        tamper_refused = True
    run(cli, "resume", journal, "--yes")
    final = json.loads(run(cli, "status", journal, "--verify-json"))
    assert final["done"] and final["solidSegments"] == len(segments)
    assert [path.stat().st_size for path in paths] == lengths
    check_output_sizes(output, sizes)
    final_hashes = {name: digest((output / name).read_bytes()) for name in NAMES}
    assert final_hashes == hashes
    assert final["recordedAllocatedRelease"] == allocation_before - sum(map(allocation, paths))
    return {"split": split, "restart": restart, "point": point, "plan_segments": segments,
            "restart_control_bytes": [original[segment["start"]] for segment in segments],
            "source_original_sha256": digest(original), "source_after_kill_sha256": digest(joined),
            "volume_lengths": lengths, "published_sha256": published, "journal_after_kill_sha256": digest(journal_bytes),
            "checkpoint": status, "allocation_before": allocation_before, "allocation_after": allocation_after,
            "allocation_released": allocation_before - allocation_after,
            "volume_free_delta": None if free_before is None else free_at_stop - free_before,
            "missing_part_and_tamper_refused": tamper_refused, "final_checkpoint": final,
            "final_hashes": final_hashes, "expected_hashes": hashes, "final_source_sha256": digest(b"".join(path.read_bytes() for path in paths))}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("--seven-zip", type=Path, default=Path(r"C:\Program Files\7-Zip\7z.exe"))
    parser.add_argument("--report", type=Path)
    args = parser.parse_args()
    cli, seven = args.cli.resolve(strict=True), args.seven_zip.resolve(strict=True)
    cases = []
    for restart in (True, False):
        with tempfile.TemporaryDirectory(prefix="arcsafe-solid-reference-") as reference:
            original, hashes = fixture(seven, Path(reference), restart)
            sizes = {name: (Path(reference) / name).stat().st_size for name in NAMES}
            for split in (False, True):
                for point in (POINTS if restart else ("BlockMemberPublished", "SolidPartZeroed", "SolidSynced", "SolidRecorded")):
                    with tempfile.TemporaryDirectory(prefix="arcsafe-solid-case-") as folder:
                        case = exercise(cli, Path(folder), original, hashes, sizes, split, restart, point)
                        cases.append(case)
                        print(f"split={split} restart={restart} {point}: allocation release {case['allocation_released']}, resume verified", flush=True)
    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps({"os": platform.platform(), "cli_sha256": digest(cli.read_bytes()), "fixture_tool": subprocess.run([seven, "i"], capture_output=True, text=True).stdout.splitlines()[1], "method": "killed process; NTFS remained mounted", "cases": cases}, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
