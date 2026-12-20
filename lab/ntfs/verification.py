"""Bottom-up process-fault verification of phases 23–26 on generated fixtures."""

import argparse
from collections import Counter
import ctypes
from ctypes import wintypes
import hashlib
import io
import json
from pathlib import Path
import platform
import random
import re
import shutil
import subprocess
import tarfile
import tempfile
import zipfile

from adaptive import execute, final_hashes, hash_file, status
from hole_punch import StandardInfo, allocation, digest, run
from solid_stream import fixture as seven_fixture
from streaming import fixture as stream_fixture

MIB = 1024 * 1024
JOURNAL_POINTS = ("JournalBeforeWrite", "JournalMidWrite", "JournalBeforeSync", "JournalAfterSync")
SEVEN = Path(r"C:\Program Files\7-Zip\7z.exe")


def allocation_shared(path):
    # Split truncation holds DELETE access. A metadata-only handle must
    # permit that access as well as the writer's existing read/write access.
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    create = kernel.CreateFileW
    create.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD, ctypes.c_void_p,
                       wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE]
    create.restype = wintypes.HANDLE
    query = kernel.GetFileInformationByHandleEx
    query.argtypes = [wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD]
    query.restype = wintypes.BOOL
    close = kernel.CloseHandle
    close.argtypes = [wintypes.HANDLE]
    close.restype = wintypes.BOOL
    handle = create(str(path), 0x80, 0x01 | 0x02 | 0x04, None, 3, 0, None)
    if handle == ctypes.c_void_p(-1).value:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        info = StandardInfo()
        if not query(handle, 1, ctypes.byref(info), ctypes.sizeof(info)):
            raise ctypes.WinError(ctypes.get_last_error())
        return info.allocation
    finally:
        close(handle)


def frames(journal):
    raw = journal.read_bytes()
    assert raw[:7] == b"ARCSAFE"
    offset = 9
    records = []
    while len(raw) - offset >= 4:
        size = int.from_bytes(raw[offset:offset + 4], "little")
        end = offset + 4 + size + 32
        if end > len(raw):
            break
        records.append((offset, end, json.loads(raw[offset + 4:end - 32])))
        offset = end
    return raw, records, len(raw) - offset


def source_hashes(parts):
    return {part.name: hash_file(part) if part.exists() else None for part in parts}


def output_hashes(output, expected):
    actual = {name: hash_file(output / name) for name in expected if (output / name).is_file()}
    assert all(expected[name] == value for name, value in actual.items())
    return actual


def make_reference(root, phase):
    if phase == 23:
        entries = {"first.bin": b"A" * (8 * MIB), "second.bin": b"B" * (9 * MIB)}
        archive = root / "generated.zip"
        with zipfile.ZipFile(archive, "w", zipfile.ZIP_STORED) as bundle:
            for name, data in entries.items():
                bundle.writestr(name, data)
        return [archive], {name: digest(data) for name, data in entries.items()}, ["--hole-punch"]
    if phase == 24:
        archive, payload = stream_fixture(root, "zip", 82)
        return [archive], {"payload.bin": hash_file(payload)}, ["--stream=64"]
    if phase == 25:
        original, expected = seven_fixture(SEVEN, root, True)
        parts = []
        for index, start in enumerate(range(0, len(original), 2 * MIB + 31), 1):
            part = root / f"generated.7z.{index:03}"
            part.write_bytes(original[start:start + 2 * MIB + 31])
            parts.append(part)
        return parts, expected, ["--stream"]
    entries = {"data.bin": b"S" * (96 * MIB)}
    archive = root / "generated.zip"
    with zipfile.ZipFile(archive, "w", zipfile.ZIP_STORED) as bundle:
        for name, data in entries.items():
            bundle.writestr(name, data)
    return [archive], {name: digest(data) for name, data in entries.items()}, ["--adaptive"]


def start_case(cli, root, reference, expected, flags, target=None, occurrence=1, corrupt=False,
               headroom=None, journal_evidence=None):
    parts = [Path(shutil.copyfile(path, root / path.name)) for path in reference]
    selected = parts[1] if len(parts) > 1 else parts[0]
    output, journal = root / "out", root / "job.journal"
    initial_hashes = source_hashes(parts)
    initial_alloc = sum(map(allocation, parts))
    initial_free = shutil.disk_usage(root).free
    floor = 0
    if headroom is not None:
        floor = initial_free - headroom
        assert 0 < floor < 1024**4
        flags = [*flags, "--keep-free", str(floor)]
    min_free = initial_free
    max_allocation_delta = 0
    observed = Counter()
    checkpoints = []
    plan = run(cli, "plan", selected, "-o", output, "--journal", journal, "--mode", "max-space",
               *flags, "--details")
    assert "Accepted:" in plan, plan

    def checkpoint(channel, line):
        nonlocal min_free, max_allocation_delta
        if channel != "stdout" or not line.startswith("CHECKPOINT "):
            return False
        point = line.split()[-1]
        observed[point] += 1
        checkpoints.append(point)
        min_free = min(min_free, shutil.disk_usage(root).free)
        paths = [p for p in parts if p.exists()]
        if output.exists():
            paths += [p for p in output.rglob("*") if p.is_file()]
        if journal.exists():
            paths.append(journal)
        max_allocation_delta = max(max_allocation_delta, sum(map(allocation_shared, paths)) - initial_alloc)
        return point == target and observed[point] == occurrence

    log, killed = execute([cli, "extract", selected, "-o", output, "--journal", journal,
                           "--mode", "max-space", *flags, "--yes", "--checkpoint-stdio"], checkpoint)
    assert killed == (target is not None), (target, occurrence, log)
    raw, records, torn = frames(journal)
    if journal_evidence is not None:
        journal_evidence.mkdir(parents=True, exist_ok=True)
        (journal_evidence / 'stopped.journal').write_bytes(raw)
    record_kinds = [next(iter(record)) if isinstance(record, dict) else record
                    for _, _, record in records[1:]]
    if target == "JournalMidWrite":
        assert torn > 4, (torn, record_kinds)
    checkpoint_state = status(cli, journal)
    if target is None:
        assert checkpoint_state["done"]
    else:
        assert checkpoint_state["done"] == ("Done" in record_kinds)
    source_at_stop = source_hashes(parts)
    outputs_at_stop = output_hashes(output, expected)
    allocated_after_stop = sum(allocation(p) for p in parts if p.exists())
    evidence = {
        "point": target, "occurrence": occurrence, "source_before": initial_hashes,
        "source_at_stop": source_at_stop, "published_at_stop": outputs_at_stop,
        "journal_at_stop_sha256": digest(raw), "journal_records": record_kinds,
        "partial_frame_bytes": torn, "checkpoint": checkpoint_state,
        "source_allocation_before": initial_alloc, "source_allocation_after_stop": allocated_after_stop,
        "observed_peak_volume_delta": initial_free - min_free,
        "observed_peak_file_allocation_delta": max_allocation_delta,
        "estimated_peak": int(re.search(r"Estimated peak additional bytes: (\d+)", plan)[1]),
        "keep_free": floor,
    }
    if corrupt:
        # A fully present but invalid digest must fail closed. Restore the
        # known-good journal before the separate torn-tail recovery experiment.
        assert not torn and len(records) >= 3
        bad = raw[:-1] + bytes([raw[-1] ^ 1])
        journal.write_bytes(bad)
        refused = subprocess.run([cli, "resume", journal, "--yes"], capture_output=True)
        assert refused.returncode != 0 and journal.read_bytes() == bad
        assert source_hashes(parts) == source_at_stop and output_hashes(output, expected) == outputs_at_stop
        evidence["corrupt_refusal"] = refused.stderr.decode(errors="replace")
        journal.write_bytes(raw[:-7])
        evidence["truncated_checkpoint"] = status(cli, journal)
    if killed:
        run(cli, "resume", journal, "--yes")
    final = status(cli, journal)
    assert final["done"] and output_hashes(output, expected) == expected
    evidence.update(final_checkpoint=final, final_hashes=expected,
                    final_source=source_hashes(parts), final_journal_sha256=hash_file(journal),
                    source_allocation_released=initial_alloc - sum(allocation(p) for p in parts if p.exists()))
    if journal_evidence is not None:
        (journal_evidence / 'final.journal').write_bytes(journal.read_bytes())
    if target is None:
        evidence.update(checkpoints=checkpoints, preflight=plan, log=log)
    return evidence


def large_tar(cli, root):
    archive = root / "generated.tar"
    data = b"T" * (128 * MIB)
    with tarfile.open(archive, "w", format=tarfile.USTAR_FORMAT) as bundle:
        info = tarfile.TarInfo("large.bin")
        info.size = len(data)
        bundle.addfile(info, io.BytesIO(data))
    with tempfile.TemporaryDirectory(prefix="arcsafe-large-tar-") as case:
        result = start_case(cli, Path(case), [archive], {"large.bin": digest(data)}, ["--hole-punch"],
                            "HoleSynced")
    assert result["source_allocation_before"] > result["source_allocation_after_stop"]
    return result


def fallback(cli, root):
    archive = root / "generated.zip"
    with zipfile.ZipFile(archive, "w", zipfile.ZIP_BZIP2) as bundle:
        bundle.writestr("file.bin", b"F" * (2 * MIB))
    original = hash_file(archive)
    refusal = run(cli, "plan", archive, "-o", root / "out", "--mode", "max-space", "--hole-punch")
    assert "Refused:" in refusal and hash_file(archive) == original
    plan = run(cli, "plan", archive, "-o", root / "out", "--mode", "max-space", "--adaptive")
    assert "Adaptive strategy: Truncation" in plan and "Accepted:" in plan
    with tempfile.TemporaryDirectory(prefix="arcsafe-fallback-") as case:
        result = start_case(cli, Path(case), [archive], {"file.bin": digest(b"F" * (2 * MIB))},
                            ["--adaptive"], "CutSynced")
    return {"explicit_sparse_refusal": refusal, "automatic_truncation": result}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("--phase", type=int, choices=range(23, 27), required=True)
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--random", type=int, default=0, help="Additional reproducible random checkpoint kills")
    args = parser.parse_args()
    cli = args.cli.resolve(strict=True)
    evidence = {"phase": args.phase, "os": platform.platform(), "cli_sha256": hash_file(cli), "cases": []}
    args.report.parent.mkdir(parents=True, exist_ok=True)

    def save():
        args.report.write_text(json.dumps(evidence, indent=2) + "\n", encoding="utf-8")

    with tempfile.TemporaryDirectory(prefix="arcsafe-verification-reference-") as folder:
        root = Path(folder)
        reference, expected, flags = make_reference(root, args.phase)

        def case(point=None, occurrence=1, corrupt=False):
            with tempfile.TemporaryDirectory(prefix=f"arcsafe-verification-{args.phase}-") as work:
                result = start_case(cli, Path(work), reference, expected, flags, point, occurrence, corrupt)
                evidence["cases"].append(result)
                save()
                print(f"phase {args.phase}: {point or 'complete'} #{occurrence} verified", flush=True)
                return result

        baseline = case()
        # Test every distinct journal transition, including an actual partial
        # frame missing its digest, a complete unsynchronized frame, and sync.
        first_records = {}
        for index, kind in enumerate(baseline["journal_records"], 1):
            first_records.setdefault(kind, index)
        for kind, position in first_records.items():
            for point in JOURNAL_POINTS:
                case(point, position)
        # Each distinct non-journal boundary, including real output writes.
        for point in dict.fromkeys(baseline["checkpoints"]):
            if point not in JOURNAL_POINTS:
                case(point)
        recorded = {23: "HoleRecorded", 24: "StreamChunkRecorded",
                    25: "SolidRecorded", 26: "StreamChunkRecorded"}[args.phase]
        case(recorded, corrupt=True)
        if args.phase == 23:
            evidence["large_tar"] = large_tar(cli, root)
            fallback_root = root / "fallback"
            fallback_root.mkdir()
            evidence["fallback"] = fallback(cli, fallback_root)
            save()
        rng = random.Random(20261218 + args.phase)
        points = baseline["checkpoints"]
        indices = rng.sample(range(len(points)), min(args.random, len(points)))
        evidence["random_seed"] = 20261218 + args.phase
        evidence["random_indices"] = indices
        save()
        for index in indices:
            case(points[index], points[:index + 1].count(points[index]))
    evidence["complete"] = True
    save()


if __name__ == "__main__":
    main()
