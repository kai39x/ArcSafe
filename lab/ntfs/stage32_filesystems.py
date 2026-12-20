"""Safe extraction and process interruption on an isolated Windows test volume."""
import argparse
import hashlib
import json
import subprocess
import tempfile
import time
import zipfile
from pathlib import Path

MIB = 1024 * 1024


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def run(cli, *args, success=True):
    result = subprocess.run([str(cli), *map(str, args)], capture_output=True, encoding="utf-8", errors="replace")
    assert (result.returncode == 0) == success, result.stdout + result.stderr
    return result.stdout + result.stderr


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("volume", type=Path)
    parser.add_argument("filesystem")
    parser.add_argument("report", type=Path)
    parser.add_argument("--qualified-refs", action="store_true")
    args = parser.parse_args()
    cli = args.cli.resolve()
    with tempfile.TemporaryDirectory(prefix="ArcSafe-stage32-", dir=args.volume) as directory:
        root = Path(directory)
        doctor = run(cli, "doctor", root)
        assert f"filesystem: {args.filesystem.lower()}" in doctor.lower(), doctor
        archive = root / "sample.zip"
        small = b"ArcSafe generated Unicode fixture"
        block = b"\xa5" * MIB
        digest = hashlib.sha256()
        with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=1) as z:
            z.writestr("日本語 文件.txt", small)
            with z.open("large.bin", "w") as data:
                for _ in range(256):
                    data.write(block)
                    digest.update(block)
        expected = {"日本語 文件.txt": hashlib.sha256(small).hexdigest(), "large.bin": digest.hexdigest()}
        original = sha(archive)
        output = root / "out"
        journal = root / "job.journal"
        plan = run(cli, "plan", archive, "-o", output, "--journal", journal)
        assert "Accepted:" in plan
        refused = run(cli, "plan", archive, "-o", output, "--mode", "max-space", "--adaptive")
        assert "Refused:" in refused, refused
        qualified = args.qualified_refs and args.filesystem.lower() == "refs"
        if not qualified:
            run(cli, "extract", archive, "-o", output, "--mode", "max-space", "--yes", success=False)
        assert sha(archive) == original and not output.exists()
        with (root / "worker.log").open("wb") as log:
            worker = subprocess.Popen([str(cli), "extract", str(archive), "-o", str(output), "--journal", str(journal)], stdout=log, stderr=log)
            killed = False
            deadline = time.monotonic() + 90
            try:
                while worker.poll() is None and time.monotonic() < deadline:
                    if (output / "日本語 文件.txt").is_file() and not (output / "large.bin").is_file():
                        worker.kill()
                        killed = True
                        break
                    time.sleep(0.005)
                worker.wait(timeout=20)
            finally:
                if worker.poll() is None:
                    worker.kill()
                    worker.wait()
        assert killed, "Worker did not stop inside extraction"
        cold = json.loads(run(cli, "status", journal, "--verify-json"))
        assert not cold["done"] and sha(archive) == original
        assert sha(output / "日本語 文件.txt") == expected["日本語 文件.txt"]
        stopped_hash = sha(journal)
        run(cli, "resume", journal)
        final = json.loads(run(cli, "status", journal, "--verify-json"))
        assert final["done"] and {name: sha(output / name) for name in expected} == expected
        assert sha(archive) == original
        evidence = {"filesystem": args.filesystem, "doctor": doctor, "plan": plan, "max_space_refusal": refused,
                    "source_sha256": original, "outputs": expected, "process_kill": True,
                    "cold_journal_sha256": stopped_hash, "final_journal_sha256": sha(journal),
                    "cold_checkpoint": cold, "final_checkpoint": final, "cli_sha256": sha(cli)}
        if qualified:
            import shutil
            candidate = root / "release.zip"
            shutil.copyfile(archive, candidate)
            target = root / "release-out"
            release_journal = root / "release.journal"
            release_plan = run(cli, "plan", candidate, "-o", target, "--journal", release_journal, "--mode", "max-space")
            assert "Accepted:" in release_plan
            run(cli, "extract", candidate, "-o", target, "--journal", release_journal,
                "--mode", "max-space", success=False)
            assert sha(candidate) == original and not target.exists()
            release_log = run(cli, "extract", candidate, "-o", target, "--journal", release_journal,
                              "--mode", "max-space", "--yes")
            release_status = json.loads(run(cli, "status", release_journal, "--verify-json"))
            assert release_status["done"] and candidate.stat().st_size == 0
            assert {name: sha(target / name) for name in expected} == expected
            evidence["max_space"] = {"plan": release_plan, "log": release_log, "status": release_status,
                                     "source_sha256": sha(candidate), "output_sha256": expected,
                                     "journal_sha256": sha(release_journal)}
        if args.filesystem.lower() == "fat32":
            # Real ZIP64 member at 4 GiB, which exceeds the FAT32 maximum by one byte.
            # The compressed fixture is small; never write the decoded giant file.
            huge = root / "limit.zip"
            zeros = bytes(16 * MIB)
            with zipfile.ZipFile(huge, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=1) as z:
                z.writestr("small.txt", small)
                with z.open("too-large.bin", "w", force_zip64=True) as data:
                    for _ in range(256):
                        data.write(zeros)
            before = sha(huge)
            refused = run(cli, "plan", huge, "-o", root / "limit-out")
            assert "Refused:" in refused and "4294967295" in refused and "4294967296" in refused, refused
            run(cli, "extract", huge, "-o", root / "limit-out", success=False)
            assert not (root / "limit-out").exists() and sha(huge) == before
            run(cli, "extract", huge, "-o", root / "selected", "--select", "small.txt")
            assert sha(root / "selected" / "small.txt") == hashlib.sha256(small).hexdigest() and sha(huge) == before
            evidence["fat32_limit"] = {"refusal": refused, "source_sha256": before, "selected_small_passed": True}
        args.report.write_text(json.dumps(evidence, indent=2, ensure_ascii=False), encoding="utf-8")
    print(f"PASS {args.filesystem}: Safe process interruption, resume, SHA-256 and capability checks")


if __name__ == "__main__":
    main()
