"""Generated large-file NTFS process-interruption matrix for Stage 24."""
import argparse
import hashlib
import json
from pathlib import Path
import platform
import random
import shutil
import subprocess
import tarfile
import tempfile
import zipfile

from hole_punch import allocation, check_output_sizes, run

MIB = 1024 * 1024


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def prefix_sha(path, length):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        while length:
            block = stream.read(min(length, MIB))
            assert block
            digest.update(block)
            length -= len(block)
    return digest.hexdigest()


def fixture(root, kind, size):
    payload = root / "payload.bin"
    rng = random.Random(20261218)
    with payload.open("wb") as file:
        for _ in range(size):
            block = rng.randbytes(MIB - 16384)
            file.write(block + block[-16384:])
    archive = root / ("original.tar" if kind == "tar" else "original.zip")
    if kind == "tar":
        with tarfile.open(archive, "w", format=tarfile.USTAR_FORMAT) as bundle:
            bundle.add(payload, arcname="payload.bin")
    else:
        previous = zipfile.ZIP64_LIMIT
        try:
            if kind == "zip64":
                zipfile.ZIP64_LIMIT = 16
            method = zipfile.ZIP_STORED if kind == "stored" else zipfile.ZIP_DEFLATED
            with zipfile.ZipFile(archive, "w", method, compresslevel=1) as bundle:
                bundle.write(payload, "payload.bin")
        finally:
            zipfile.ZIP64_LIMIT = previous
    return archive, payload


def plan_from(journal):
    with journal.open("rb") as stream:
        assert stream.read(9) == b"ARCSAFE\x0b\n"
        return json.loads(stream.read(int.from_bytes(stream.read(4), "little")))


def compare_source(original, source, holes):
    assert original.stat().st_size == source.stat().st_size
    length = source.stat().st_size
    holes = [(s, e) for s, e in holes if s < e]
    with original.open("rb") as before, source.open("rb") as after:
        at = 0
        for start, end in [*holes, (length, length)]:
            assert at <= start
            while at < start:
                size = min(MIB, start - at)
                assert before.read(size) == after.read(size)
                at += size
            before.seek(end)
            while at < end:
                size = min(MIB, end - at)
                assert after.read(size) == bytes(size)
                at += size


def exercise(cli, root, original, payload, batch, point, occurrence, tamper=False):
    source = root / original.name
    shutil.copyfile(original, source)
    output, journal = root / "out", root / "job.journal"
    before = allocation(source)
    free_before = None
    seen = 0
    with tempfile.TemporaryFile(mode="w+t", encoding="utf-8") as errors:
        with subprocess.Popen([cli, "extract", source, "-o", output, "--journal", journal,
              "--mode", "max-space", f"--stream={batch}", "--yes", "--checkpoint-stdio"],
              stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=errors, text=True) as child:
            try:
                for line in child.stdout:
                    if not line.startswith("CHECKPOINT "):
                        continue
                    _, _, name = line.split()
                    if name == "StreamChunkReady":
                        free_before = shutil.disk_usage(root).free
                    if name == point:
                        seen += 1
                        if seen == occurrence:
                            free_at_stop = shutil.disk_usage(root).free
                            child.kill()
                            child.wait(timeout=15)
                            break
                    child.stdin.write("continue\n")
                    child.stdin.flush()
                else:
                    errors.seek(0)
                    raise AssertionError(f"Worker ended before {point} #{occurrence}: {errors.read()}")
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait(timeout=15)
    state = json.loads(run(cli, "status", journal, "--verify-json"))
    plan = plan_from(journal)
    chunks = plan["stream_chunks"]["0"]
    extent = plan["entries"][0]["extent"]
    mid_batch = point == "StreamBatchWriting"
    durable = occurrence - int(mid_batch)
    assert state["completed"] == 0 and state["streamOutputBytes"] == chunks[durable - 1]["output"]
    assert state["streamChunks"] == occurrence - (point != "StreamChunkRecorded")
    assert state["streamPending"] == (point not in ("StreamChunkRecorded", "StreamBatchWriting"))
    count = occurrence - (point in ("StreamChunkReady", "StreamSparseMarked", "StreamBatchWriting"))
    holes = []
    first = (extent["data"] + MIB - 1) // MIB * MIB
    last = (extent["data"] + extent["packed"]) // MIB * MIB
    for chunk in chunks[:count]:
        end = min(last, max(first, (extent["data"] + chunk["input"] - bool(chunk["bits"])) // MIB * MIB))
        holes.append((first, end))
        first = end
    compare_source(original, source, holes)
    after = allocation(source)
    assert not count or before > after
    staged = next(output.rglob("payload.part"))
    partial = prefix_sha(payload, state["streamOutputBytes"])
    assert partial == prefix_sha(staged, state["streamOutputBytes"])
    uncommitted = staged.stat().st_size - state["streamOutputBytes"]
    assert uncommitted > 0 if mid_batch else uncommitted == 0
    source_hash = sha(source)
    journal_hash = sha(journal)
    if tamper:
        with staged.open("r+b") as file:
            first_byte = file.read(1)
            file.seek(0)
            file.write(bytes([first_byte[0] ^ 1]))
        assert subprocess.run([cli, "resume", journal, "--yes"], capture_output=True).returncode != 0
        assert sha(source) == source_hash and sha(journal) == journal_hash
        assert subprocess.run([cli, "clean", journal], capture_output=True).returncode != 0
        with staged.open("r+b") as file:
            file.write(first_byte)
        assert subprocess.run([cli, "clean", journal], capture_output=True).returncode != 0
        with source.open("r+b") as file:
            first_byte = file.read(1)
            file.seek(0)
            file.write(bytes([first_byte[0] ^ 1]))
        damaged = sha(source)
        assert subprocess.run([cli, "resume", journal, "--yes"], capture_output=True).returncode != 0
        assert sha(source) == damaged and sha(journal) == journal_hash
        with source.open("r+b") as file:
            file.write(first_byte)
        assert sha(source) == source_hash
    if mid_batch:
        with staged.open("r+b") as file:
            file.seek(state["streamOutputBytes"])
            file.write(b"uncommitted data")
    run(cli, "resume", journal, "--yes")
    final = json.loads(run(cli, "status", journal, "--verify-json"))
    assert final["done"] and source.stat().st_size == original.stat().st_size
    check_output_sizes(output, {"payload.bin": payload.stat().st_size})
    final_hash = sha(output / "payload.bin")
    assert final_hash == sha(payload)
    assert final["recordedAllocatedRelease"] == before - allocation(source)
    return {"batch": batch, "point": point, "occurrence": occurrence, "checkpoint": state,
            "checkpoint_bits": chunks[durable - 1]["bits"], "source_original_sha256": sha(original),
            "source_at_stop_sha256": source_hash, "partial_sha256": partial, "journal_at_stop_sha256": journal_hash,
            "source_allocation_before": before, "source_allocation_after": after, "allocation_released": before - after,
            "volume_free_delta": free_at_stop - free_before, "holes": holes, "tamper_refused": tamper,
            "discarded_uncommitted_bytes": uncommitted,
            "final_checkpoint": final, "final_sha256": final_hash, "expected_sha256": sha(payload)}


def exercise_budget(cli, root, original, payload):
    source = root / original.name
    shutil.copyfile(original, source)
    output, journal = root / "out", root / "job.journal"
    available = shutil.disk_usage(root).free
    headroom = 128 * MIB
    reserve = available - headroom
    if not 0 < reserve <= 1024**4:
        return {"skipped": "Effective free-space floor is outside CLI range"}
    flags = (source, "-o", output, "--journal", journal, "--mode", "max-space", "--keep-free", str(reserve))
    ordinary = run(cli, "plan", *flags, "--eof-only")
    assert "Refused: Insufficient free space" in ordinary, ordinary
    streamed = run(cli, "plan", *flags, "--stream=auto")
    assert "Accepted:" in streamed, streamed
    assert payload.stat().st_size > headroom and not journal.exists() and not output.exists()
    run(cli, "extract", *flags, "--stream=auto", "--yes")
    final = json.loads(run(cli, "status", journal, "--verify-json"))
    check_output_sizes(output, {"payload.bin": payload.stat().st_size})
    free_after = shutil.disk_usage(root).free
    assert final["done"] and sha(output / "payload.bin") == sha(payload) and free_after >= reserve
    print(f"Streaming with {headroom} bytes of allowed headroom completed a {payload.stat().st_size}-byte member", flush=True)
    return {"headroom": headroom, "reserved_free_bytes": reserve, "free_after": free_after,
            "file_bytes": payload.stat().st_size, "ordinary_plan": ordinary, "streaming_plan": streamed,
            "final_sha256": sha(output / "payload.bin"), "expected_sha256": sha(payload), "final_checkpoint": final}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("--report", type=Path)
    parser.add_argument("--quick", action="store_true")
    args = parser.parse_args()
    cli = args.cli.resolve(strict=True)
    matrix = [("zip", 160, [("64", "StreamChunkReady", 1, False), ("64", "StreamSparseMarked", 1, False),
                             ("64", "StreamHoleZeroed", 1, False), ("64", "StreamHoleSynced", 1, True),
                             ("64", "StreamChunkRecorded", 2, False), ("64", "StreamBatchWriting", 2, False)])]
    if not args.quick:
        matrix.extend([("zip64", 300, [("128", "StreamHoleSynced", 1, False), ("256", "StreamChunkRecorded", 1, False), ("auto", "StreamHoleSynced", 1, False)]),
                       ("stored", 140, [("64", "StreamHoleSynced", 1, False)]),
                       ("tar", 140, [("64", "StreamChunkRecorded", 1, False)])])
    cases = []
    budget = None
    for kind, size, tests in matrix:
        with tempfile.TemporaryDirectory(prefix="arcsafe-stream-reference-") as reference:
            original, payload = fixture(Path(reference), kind, size)
            for batch, point, occurrence, tamper in tests:
                with tempfile.TemporaryDirectory(prefix="arcsafe-stream-case-") as folder:
                    case = exercise(cli, Path(folder), original, payload, batch, point, occurrence, tamper)
                    case.update(format=kind, file_bytes=size * MIB)
                    cases.append(case)
                    print(f"{kind} {batch} {point} #{occurrence}: resumed at {case['checkpoint']['streamOutputBytes']} bytes, allocation release {case['allocation_released']}", flush=True)
            if kind == "zip" and not args.quick:
                with tempfile.TemporaryDirectory(prefix="arcsafe-stream-budget-") as folder:
                    budget = exercise_budget(cli, Path(folder), original, payload)
    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps({"os": platform.platform(), "cli_sha256": sha(cli), "method": "process termination; storage remained powered", "cases": cases, "budget_test": budget}, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
