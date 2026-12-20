"""Stage 30 process interruption matrix; generated disk-image bytes only."""
import argparse
import hashlib
import json
from pathlib import Path
import random
import shutil
import tempfile

from adaptive import execute, hash_file, status
from compressed_tar import CODECS, failure
from hole_punch import allocation, run
from verification import frames


MIB = 1024 * 1024
POINTS = (
    ("StreamBatchWriting", 1), ("JournalBeforeWrite", 1),
    ("JournalMidWrite", 1), ("JournalAfterSync", 1),
    ("StreamChunkReady", 1), ("StreamSparseMarked", 1),
    ("StreamHoleZeroed", 1), ("StreamHoleSynced", 1),
    ("StreamChunkRecorded", 1), ("StreamBatchWriting", 2),
    ("StreamChunkRecorded", 2), ("Published", 1),
    ("HoleZeroed", 1), ("HoleRecorded", 1),
)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def fixture():
    rng = random.Random(30)
    return (bytes(2048) + rng.randbytes(2 * MIB + 32768),
            rng.randbytes(2 * MIB + 65536),
            rng.randbytes(2 * MIB + 98304))


def retained(original, chunks, count):
    result = bytearray(original)
    end = chunks[count - 1]["input"] // MIB * MIB if count else 0
    result[:end] = bytes(end)
    return bytes(result)


def exercise(cli, root, codec, original, expected, point, occurrence, expected_chunks=3):
    archive = root / f"disk.img.{codec}"
    output, journal = root / "output", root / "journal"
    archive.write_bytes(original)
    initial = allocation(archive)
    free = {}
    seen = 0

    def checkpoint(channel, line):
        nonlocal seen
        if channel != "stdout" or not line.startswith("CHECKPOINT "):
            return False
        boundary = line.split()[-1]
        if boundary == "StreamChunkReady" and "before_release" not in free:
            free["before_release"] = shutil.disk_usage(root).free
        if boundary == point:
            seen += 1
            if seen == occurrence:
                free["at_kill"] = shutil.disk_usage(root).free
                return True
        return False

    log, killed = execute([cli, "extract", archive, "-o", output, "--journal", journal,
                           "--mode", "max-space", "--hole-punch", "--yes",
                           "--checkpoint-stdio"], checkpoint)
    assert killed, log
    cold = status(cli, journal)
    raw, records, torn = frames(journal)
    assert raw[:9] == b"ARCSAFE\x12\n"
    plan = records[0][2]
    chunks = plan["stream_chunks"]["0"]
    assert len(chunks) == expected_chunks
    final_file = output / "disk.img"
    final_boundary = point in ("Published", "HoleZeroed", "HoleRecorded")
    holes = len(chunks) - 1 if final_boundary else cold["streamChunks"]
    if point in ("StreamHoleZeroed", "StreamHoleSynced", "HoleZeroed", "HoleRecorded"):
        holes += 1
    assert archive.read_bytes() == retained(original, chunks, holes)
    at_kill = allocation(archive)
    if holes:
        assert at_kill < initial
    prefix = cold["streamOutputBytes"]
    staged_hash = None
    if final_boundary:
        assert hash_file(final_file) == sha(expected)
    else:
        assert not final_file.exists()
        staged = next(output.rglob("payload.part"))
        with staged.open("rb") as stream:
            staged_hash = sha(stream.read(prefix))
        assert staged_hash == sha(expected[:prefix])
    tamper = {}
    if point == "StreamChunkRecorded" and occurrence == 1:
        source_hash, journal_hash = hash_file(archive), hash_file(journal)
        for label, path, offset in (
            ("staged_prefix", staged, 0),
            ("retained_source", archive, chunks[0]["input"]),
            ("journal_digest", journal, journal.stat().st_size - 1),
        ):
            with path.open("r+b") as stream:
                stream.seek(offset)
                byte = stream.read(1)
                stream.seek(offset)
                stream.write(bytes([byte[0] ^ 1]))
            tamper[label] = failure([cli, "resume", journal, "--yes"])
            with path.open("r+b") as stream:
                stream.seek(offset)
                stream.write(byte)
            assert hash_file(archive) == source_hash and hash_file(journal) == journal_hash
    run(cli, "resume", journal, "--yes")
    final = status(cli, journal)
    assert final["done"] and hash_file(final_file) == sha(expected)
    assert archive.read_bytes() == retained(original, chunks, len(chunks))
    report = {
        "codec": codec, "point": point, "occurrence": occurrence, "result": "PASS",
        "source_sha256": sha(original), "cold_source_sha256": sha(retained(original, chunks, holes)),
        "final_source_sha256": hash_file(archive), "output_sha256": sha(expected),
        "verified_staged_prefix_sha256": staged_hash,
        "cold_journal_sha256": sha(raw), "final_journal_sha256": hash_file(journal),
        "cold_checkpoint": cold, "final_checkpoint": final, "torn_bytes": torn,
        "source_allocation_before": initial, "source_allocation_released_at_kill": initial - at_kill,
        "source_allocation_released_final": initial - allocation(archive), "volume_free": free,
        "tamper_refusals": tamper, "log": log,
    }
    return report, raw, journal.read_bytes()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("evidence", type=Path)
    parser.add_argument("--supplement", action="store_true",
                        help="Test one-unit fallback interruption and configured space refusal.")
    args = parser.parse_args()
    cli, evidence = args.cli.resolve(strict=True), args.evidence.resolve()
    evidence.mkdir(parents=True, exist_ok=False)
    parts = fixture()
    expected = b"".join(parts)
    results = []
    for codec, compress in CODECS.items():
        original = b"".join(compress(part) for part in parts)
        if args.supplement:
            single = compress(parts[0])
            for point in ("Published", "HoleZeroed"):
                with tempfile.TemporaryDirectory(prefix="arcsafe-single-fallback-") as name:
                    report, cold, final = exercise(cli, Path(name), codec, single, parts[0], point, 1, 1)
                    label = f"{codec}-single-{point}"
                    (evidence / f"{label}.cold.journal").write_bytes(cold)
                    (evidence / f"{label}.final.journal").write_bytes(final)
                    (evidence / f"{label}.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
                    results.append(report)
                    print(f"{label}: PASS, released {report['source_allocation_released_at_kill']} bytes at kill", flush=True)
            with tempfile.TemporaryDirectory(prefix="arcsafe-single-reserve-") as name:
                root = Path(name)
                source, output, journal = root / f"disk.img.{codec}", root / "out", root / "journal"
                source.write_bytes(original)
                floor = shutil.disk_usage(root).free - MIB
                refused = failure([cli, "extract", source, "-o", output, "--journal", journal,
                                   "--mode", "max-space", "--hole-punch", "--keep-free", str(floor), "--yes"])
                assert refused["exit"] == 3 and not output.exists() and not journal.exists()
                assert source.read_bytes() == original
                results.append({"codec": codec, "case": "Insufficient configured headroom",
                                "result": "PASS", "refusal": refused, "source_sha256": sha(original)})
                print(f"{codec}-insufficient-space: PASS", flush=True)
            continue
        with tempfile.TemporaryDirectory(prefix="arcsafe-single-safe-") as name:
            root = Path(name)
            archive = root / f"disk.img.{codec}"
            archive.write_bytes(original)
            output = root / "output"
            run(cli, "extract", archive, "-o", output)
            assert hash_file(archive) == sha(original) and hash_file(output / "disk.img") == sha(expected)
            results.append({"codec": codec, "case": "Safe", "result": "PASS",
                            "source_sha256": sha(original), "output_sha256": sha(expected)})
            bad = root / f"truncated.img.{codec}"
            bad.write_bytes(original[:-8])
            failed = failure([cli, "extract", bad, "-o", root / "bad-out", "--mode",
                              "max-space", "--hole-punch", "--yes"])
            assert bad.read_bytes() == original[:-8] and not (root / "bad-out").exists()
            results.append({"codec": codec, "case": "Truncated", "result": "PASS", "refusal": failed})
        for point, occurrence in POINTS:
            with tempfile.TemporaryDirectory(prefix="arcsafe-single-kill-") as name:
                report, cold, final = exercise(cli, Path(name), codec, original, expected, point, occurrence)
                label = f"{codec}-{point}-{occurrence}"
                (evidence / f"{label}.cold.journal").write_bytes(cold)
                (evidence / f"{label}.final.journal").write_bytes(final)
                (evidence / f"{label}.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
                results.append(report)
                print(f"{label}: PASS, released {report['source_allocation_released_at_kill']} bytes at kill", flush=True)
    (evidence / "summary.json").write_text(json.dumps(results, indent=2), encoding="utf-8")
    (evidence / "SHA256SUMS.txt").write_text(
        "".join(f"{hash_file(path)}  {path.name}\n" for path in sorted(evidence.iterdir()) if path.is_file()),
        encoding="ascii",
    )
    print(f"{len(results)}/{len(results)} passed", flush=True)


if __name__ == "__main__":
    main()
