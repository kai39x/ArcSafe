"""Release CLI process-kill, prefix-allocation and recovery tests for stage 29."""

import argparse
import bz2
import gzip
import hashlib
import io
import json
import lzma
from pathlib import Path
import random
import shutil
import subprocess
import tarfile
import tempfile
import zipfile

import zstandard

from adaptive import execute, hash_file, status
from hole_punch import allocation, run
from verification import frames

MIB = 1024 * 1024
CODECS = {"gz": gzip.compress, "bz2": bz2.compress, "xz": lzma.compress,
          "zst": zstandard.ZstdCompressor(level=1, write_checksum=True).compress}
POINTS = ("StageWriting", "JournalMidWrite", "Published", "SolidReady", "SolidSparseMarked",
          "SolidPartZeroed", "SolidSynced", "SolidRecorded")


def digest(data):
    return hashlib.sha256(data).hexdigest()


def fixture():
    rng = random.Random(29)
    entries = {name: rng.randbytes(2 * MIB + extra) for name, extra in
               [("first.bin", 32768), ("second.bin", 65536), ("third.bin", 98304)]}
    raw = io.BytesIO()
    ends = []
    with tarfile.open(fileobj=raw, mode="w", format=tarfile.USTAR_FORMAT) as tar:
        for name, data in entries.items():
            entry = tarfile.TarInfo(name)
            entry.size = len(data)
            tar.addfile(entry, io.BytesIO(data))
            ends.append(raw.tell())
    data = raw.getvalue()
    first, second, _ = ends
    return entries, data, (data[:first], data[first:first + 8192], data[first + 8192:second], data[second:])


def failure(command):
    result = subprocess.run(command, capture_output=True, text=True, errors="replace")
    assert result.returncode != 0, result.stdout + result.stderr
    return {"exit": result.returncode, "detail": result.stderr.strip()}


def exercise(cli, root, codec, compressed, expected, point, occurrence=1, single=False):
    archive, output, journal = root / f"sample.tar.{codec}", root / "out", root / "journal"
    archive.write_bytes(compressed)
    initial = allocation(archive)
    free = {}
    seen = 0

    def checkpoint(channel, line):
        nonlocal seen
        if channel != "stdout" or not line.startswith("CHECKPOINT "):
            return False
        boundary = line.split()[-1]
        if boundary == "SolidReady" and "before_release" not in free:
            free["before_release"] = shutil.disk_usage(root).free
        if boundary == point:
            seen += 1
            if seen == occurrence:
                free["interrupted"] = shutil.disk_usage(root).free
                return True
        return False

    log, killed = execute([cli, "extract", archive, "-o", output, "--journal", journal, "--mode", "max-space",
                           "--hole-punch", "--yes", "--checkpoint-stdio"], checkpoint)
    assert killed, log
    cold = status(cli, journal)
    raw, records, torn = frames(journal)
    assert raw[:9] == b"ARCSAFE\x11\n" and cold["compressedTar"]
    plan = records[0][2]
    groups = plan["solid_segments"]
    assert len(groups) == (1 if single else 3) and groups[0]["holes"][0][0] == 0
    if point in ("SolidReady", "SolidSparseMarked", "SolidPartZeroed", "SolidSynced"):
        assert cold["solidPending"] and cold["completed"] == groups[cold["solidSegments"]]["last"]
        assert records[-1][2] == {"SolidReady": {"segment": cold["solidSegments"]}}
    elif point == "SolidRecorded":
        assert not cold["solidPending"] and cold["solidSegments"] == occurrence
    prior = bytearray(compressed)
    for segment in groups[:cold["solidSegments"]]:
        for start, end in segment["holes"]:
            prior[start:end] = bytes(end - start)
    if point in ("SolidPartZeroed", "SolidSynced"):
        for start, end in groups[cold["solidSegments"]]["holes"]:
            prior[start:end] = bytes(end - start)
    assert archive.read_bytes() == prior
    allocated = allocation(archive)
    if point in ("SolidPartZeroed", "SolidSynced", "SolidRecorded"):
        assert initial > allocated
    published = {name: hash_file(output / name) for name in expected if (output / name).exists()}
    assert all(expected[name] == value for name, value in published.items())
    tamper = {}
    if point == "SolidRecorded" and occurrence == 1 and not single:
        offset = groups[1]["start"]
        changed = bytearray(archive.read_bytes())
        changed[offset] ^= 1
        with archive.open("r+b") as f:
            f.seek(offset)
            f.write(changed[offset:offset + 1])
        tamper["retained_source"] = failure([cli, "resume", journal, "--yes"])
        assert archive.read_bytes() == changed
        # Restore one test byte in place, preserving the sparse allocation.
        with archive.open("r+b") as f:
            f.seek(offset)
            f.write(compressed[offset:offset + 1])
            f.flush()
        file = output / "first.bin"
        data = file.read_bytes()
        file.write_bytes(b"\0" + data[1:] if data[0] else b"\x01" + data[1:])
        tamper["published"] = failure([cli, "resume", journal, "--yes"])
        file.write_bytes(data)
        restored = root / "remaining.zip"
        run(cli, "restore", journal, "-o", restored)
        with zipfile.ZipFile(restored) as bundle:
            assert bundle.testzip() is None and set(bundle.namelist()) == set(expected) - set(published)
            assert all(digest(bundle.read(name)) == expected[name] for name in bundle.namelist())
    run(cli, "resume", journal, "--yes")
    final = status(cli, journal)
    assert final["done"] and final["solidSegments"] == len(groups)
    assert {name: hash_file(output / name) for name in expected} == expected
    remaining = bytearray(compressed)
    for group in groups:
        for start, end in group["holes"]:
            remaining[start:end] = bytes(end - start)
    assert archive.read_bytes() == remaining
    return {"codec": codec, "single": single, "point": point, "occurrence": occurrence, "result": "PASS",
            "source_before_sha256": digest(compressed), "source_at_stop_sha256": digest(prior),
            "source_final_sha256": hash_file(archive), "output_sha256": expected, "published_at_stop": published,
            "checkpoint": cold, "final_checkpoint": final, "cold_journal_sha256": digest(raw),
            "final_journal_sha256": hash_file(journal), "torn_bytes": torn,
            "source_allocation_initial": initial, "source_allocation_released_at_stop": initial - allocated,
            "source_allocation_released_final": initial - allocation(archive), "volume_free": free,
            "tamper_rejections": tamper, "log": log}, raw, journal


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("evidence", type=Path)
    args = parser.parse_args()
    cli, evidence = args.cli.resolve(), args.evidence.resolve()
    evidence.mkdir(parents=True, exist_ok=False)
    entries, raw, slices = fixture()
    expected = {name: digest(data) for name, data in entries.items()}
    rows = []
    with tempfile.TemporaryDirectory(prefix="arcsafe-stage29-") as temp:
        root = Path(temp)
        for codec, compress in CODECS.items():
            compressed = b"".join(compress(part) for part in slices)
            safe = root / f"safe.tar.{codec}"
            safe.write_bytes(compressed)
            output = root / f"safe-{codec}"
            run(cli, "extract", safe, "-o", output)
            assert safe.read_bytes() == compressed
            assert {name: hash_file(output / name) for name in expected} == expected
            rows.append({"codec": codec, "mode": "Safe", "result": "PASS", "source_sha256": hash_file(safe), "output_sha256": expected})
            reserved_output = root / f"reserved-{codec}"
            floor = shutil.disk_usage(root).free - MIB
            refusal = failure([cli, "extract", safe, "-o", reserved_output, "--mode", "max-space", "--hole-punch", "--keep-free", str(floor), "--yes"])
            assert refusal["exit"] == 3 and safe.read_bytes() == compressed and not reserved_output.exists()
            rows.append({"codec": codec, "mode": "Insufficient headroom", "result": "PASS", "refusal": refusal})
            corrupted = root / f"bad.tar.{codec}"
            damaged = bytearray(compressed)
            damaged[len(damaged) // 2] ^= 1
            corrupted.write_bytes(damaged)
            refused_output = root / f"refused-{codec}"
            refusal = failure([cli, "extract", corrupted, "-o", refused_output, "--mode", "max-space", "--hole-punch", "--yes"])
            assert corrupted.read_bytes() == damaged and not refused_output.exists()
            rows.append({"codec": codec, "mode": "Max-Space corruption refusal", "result": "PASS", "refusal": refusal})
            for point, count, single in [(p, 1, False) for p in POINTS] + [("SolidRecorded", 2, False), ("SolidRecorded", 1, True)]:
                label = f"{codec}-{'single' if single else 'multi'}-{point}-{count}"
                with tempfile.TemporaryDirectory(dir=root) as case:
                    result, cold, journal = exercise(cli, Path(case), codec, compress(raw) if single else compressed, expected, point, count, single)
                    (evidence / (label + ".json")).write_text(json.dumps(result, indent=2), encoding="utf-8")
                    (evidence / (label + ".cold.journal")).write_bytes(cold)
                    shutil.copyfile(journal, evidence / (label + ".final.journal"))
                    rows.append({"codec": codec, "mode": "Max-Space", "case": label, "result": "PASS",
                                 "released": result["source_allocation_released_at_stop"]})
                    print(label, "PASS", result["source_allocation_released_at_stop"], flush=True)
    (evidence / "summary.json").write_text(json.dumps({"cli_sha256": hash_file(cli), "cases": rows}, indent=2), encoding="utf-8")
    print(f"{len(rows)} cases passed")


if __name__ == "__main__":
    main()
