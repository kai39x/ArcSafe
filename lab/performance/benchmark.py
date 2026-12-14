"""Compare end-to-end Release CLI extraction on generated Windows NTFS fixtures."""

import argparse
import csv
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import statistics
import subprocess
import tempfile
import time
import zipfile


ENTRY_BYTES = 6 * 1024 * 1024
NAMES = [f"sample-{index:02}.bin" for index in range(12)]


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def fixtures(root, seven_zip):
    payloads = root / "fixtures"
    payloads.mkdir()
    template = hashlib.shake_256(b"ArcSafe benchmark template").digest(3 * 65536)
    expected = {}
    for name in NAMES:
        path = payloads / name
        with path.open("wb") as stream:
            for index in range(ENTRY_BYTES // 65536):
                start = (index % 5) * 2048
                stream.write(template[start:start + 49152])
                stream.write(hashlib.shake_256(f"{name}:{index}".encode()).digest(16384))
        expected[name] = digest(path)

    archive = root / "fixture.zip"
    previous = zipfile.ZIP64_LIMIT
    try:
        zipfile.ZIP64_LIMIT = 1024
        with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED) as writer:
            for name in NAMES:
                writer.write(payloads / name, name)
    finally:
        zipfile.ZIP64_LIMIT = previous
    with archive.open("rb") as stream:
        stream.seek(-42, os.SEEK_END)
        assert stream.read(4) == b"PK\x06\x07"

    seven = root / "fixture.7z"
    subprocess.run([seven_zip, "a", "-t7z", "-m0=LZMA2", "-ms=2f", seven, *NAMES],
                   cwd=payloads, check=True, capture_output=True)
    listing = subprocess.check_output([seven_zip, "l", "-slt", seven], text=True)
    blocks = re.findall(r"^Block = (\d+)$", listing, re.MULTILINE)
    assert blocks == [str(index // 2) for index in range(len(NAMES))], blocks
    return [("zip64-deflate", archive, 4), ("7z-solid-lzma2", seven, 2)], expected


def run_trial(cli, root, archive, mode, workers, expected):
    with tempfile.TemporaryDirectory(prefix="trial-", dir=root) as folder:
        folder = Path(folder)
        source = folder / archive.name
        out = folder / "out"
        journal = folder / "journal"
        shutil.copyfile(archive, source)
        original = digest(source)
        flags = ["--yes"] if mode == "max-space" else []
        start = time.perf_counter()
        result = subprocess.run([cli, "extract", source, "-o", out, "--mode", mode,
                                 "--workers", str(workers), "--journal", journal, *flags],
                                capture_output=True, text=True)
        seconds = time.perf_counter() - start
        assert result.returncode == 0, result.stdout + result.stderr
        batches = [int(count) for count in re.findall(r"Decoding (\d+) independent ranges in parallel", result.stderr)]
        assert bool(batches) == (workers > 1), result.stderr
        observed = {path.relative_to(out).as_posix(): digest(path) for path in out.rglob("*") if path.is_file()}
        assert observed == expected, observed
        state = json.loads(subprocess.check_output([cli, "status", journal, "--verify-json"], text=True))
        assert state["done"] and state["completed"] == len(expected) and state["pending"] is None
        remaining = digest(source)
        if mode == "safe":
            assert remaining == original
        elif archive.suffix == ".zip":
            assert source.stat().st_size == 0
        else:
            with archive.open("rb") as stream:
                assert source.read_bytes() == stream.read(32)
        return seconds, len(batches), max(batches, default=1), remaining


def test_recovery(cli, root, archive, workers, expected, boundary):
    with tempfile.TemporaryDirectory(prefix="interruption-", dir=root) as folder:
        folder = Path(folder)
        source = folder / archive.name
        out = folder / "out"
        journal = folder / "journal"
        shutil.copyfile(archive, source)
        with (folder / "worker.log").open("w+") as log:
            worker = subprocess.Popen([cli, "extract", source, "-o", out, "--journal", journal,
                                       "--mode", "max-space", "--workers", str(workers), "--yes",
                                       "--checkpoint-stdio"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                      stderr=log, text=True)
            try:
                for line in worker.stdout:
                    if line.strip() == f"CHECKPOINT 1 {boundary}":
                        break
                    worker.stdin.write("continue\n")
                    worker.stdin.flush()
                else:
                    log.seek(0)
                    raise AssertionError(log.read())
            finally:
                worker.kill()
                worker.communicate(timeout=10)
            log.seek(0)
            assert "independent ranges in parallel" in log.read()

        checkpoint = json.loads(subprocess.check_output([cli, "status", journal, "--verify-json"], text=True))
        count = 2 if archive.suffix == ".7z" else 1
        inside_block = boundary == "BlockMemberPublished"
        recorded = boundary == "CutRecorded"
        assert checkpoint["completed"] == (count if recorded else count - 1)
        assert checkpoint["pending"] == (None if recorded or inside_block else "Published")
        published = {path.name: digest(path) for path in out.iterdir() if path.is_file()}
        names = NAMES[-count:][:1] if inside_block else NAMES[-count:]
        assert published == {name: expected[name] for name in names}
        retained = source.read_bytes()
        original_length = archive.stat().st_size
        assert len(retained) <= original_length
        assert (len(retained) == original_length) == inside_block
        with archive.open("rb") as stream:
            assert retained == stream.read(len(retained))
        journal_digest = digest(journal)
        restart = subprocess.run([cli, "resume", journal, "--yes"], capture_output=True, text=True)
        assert restart.returncode == 0, restart.stderr
        assert {path.name: digest(path) for path in out.iterdir() if path.is_file()} == expected
        final = json.loads(subprocess.check_output([cli, "status", journal, "--verify-json"], text=True))
        assert final["done"] and final["completed"] == len(expected)
        return dict(boundary=boundary, checkpoint=checkpoint, published_sha256=published,
                    retained_bytes=len(retained), retained_sha256=hashlib.sha256(retained).hexdigest(),
                    journal_sha256=journal_digest, final_checkpoint=final, final_journal_sha256=digest(journal))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("seven_zip", type=Path)
    parser.add_argument("results", type=Path)
    parser.add_argument("--repetitions", type=int, default=5)
    args = parser.parse_args()
    if args.repetitions < 1:
        parser.error("--repetitions must be positive")
    cli = args.cli.resolve(strict=True)
    seven_zip = args.seven_zip.resolve(strict=True)
    results = args.results.resolve()
    results.mkdir(parents=True, exist_ok=True)
    rows = []
    summary = []
    recovery = {}
    with tempfile.TemporaryDirectory(prefix="arcsafe-bench-", dir=results.parent) as directory:
        root = Path(directory)
        archives, expected = fixtures(root, seven_zip)
        for format_name, archive, parallel in archives:
            original = digest(archive)
            for mode in ("safe", "max-space"):
                reference_prefix = None
                elapsed = {1: [], parallel: []}
                for trial in range(args.repetitions):
                    order = (1, parallel) if trial % 2 == 0 else (parallel, 1)
                    for workers in order:
                        seconds, batches, maximum, remaining = run_trial(cli, root, archive, mode, workers, expected)
                        if reference_prefix is None:
                            reference_prefix = remaining
                        assert remaining == reference_prefix
                        elapsed[workers].append(seconds)
                        rows.append(dict(format=format_name, mode=mode, trial=trial + 1, workers=workers,
                                         seconds=round(seconds, 6), parallel_batches=batches, peak_workers=maximum,
                                         source_sha256=original, retained_sha256=remaining))
                serial = statistics.median(elapsed[1])
                concurrent = statistics.median(elapsed[parallel])
                summary.append(dict(format=format_name, mode=mode, workers=parallel, serial_seconds=round(serial, 6),
                                    parallel_seconds=round(concurrent, 6), speedup=round(serial / concurrent, 4)))
                print(f"{format_name} {mode}: {serial:.3f} s → {concurrent:.3f} s ({serial / concurrent:.2f}x)", flush=True)
            boundaries = ("Truncated", "CutRecorded")
            if archive.suffix == ".7z":
                boundaries = ("BlockMemberPublished", *boundaries)
            recovery[format_name] = [test_recovery(cli, root, archive, parallel, expected, boundary)
                                     for boundary in boundaries]
        metadata = dict(os=platform.platform(), processor=platform.processor(), logical_cpus=os.cpu_count(), worker_sha256=digest(cli),
                        repetitions=args.repetitions, uncompressed_bytes=ENTRY_BYTES * len(NAMES),
                        archives={name: dict(bytes=path.stat().st_size, sha256=digest(path)) for name, path, _ in archives},
                        output_sha256=expected, summary=summary)
    with (results / "timings.csv").open("w", newline="", encoding="utf-8") as stream:
        writer = csv.DictWriter(stream, fieldnames=list(rows[0]))
        writer.writeheader()
        writer.writerows(rows)
    (results / "report.json").write_text(json.dumps(metadata, indent=2) + "\n", encoding="utf-8")
    (results / "recovery.json").write_text(json.dumps(recovery, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
