"""Combined adaptive/streaming and split Solid/space-wait recoveries."""

import argparse
import json
from pathlib import Path
import shutil
import tempfile

from adaptive import execute, filler, hash_file, status
from hole_punch import allocation, run
from streaming import fixture as stream_fixture
from verification import MIB, make_reference, output_hashes, source_hashes, start_case


def split_solid_wait(cli, root, reference, expected):
    paths = [Path(shutil.copyfile(part, root / part.name)) for part in reference]
    source = source_hashes(paths)
    output, journal, pressure = root / "out", root / "journal", root / "pressure.bin"
    floor = shutil.disk_usage(root).free - 192 * MIB
    assert 0 < floor < 1024**4
    plan = run(cli, "plan", paths[1], "-o", output, "--journal", journal, "--mode", "max-space",
               "--adaptive", "--wait-for-space", "--keep-free", str(floor), "--details")
    assert "Adaptive strategy: Hole Punching" in plan and "Accepted:" in plan, plan
    before = sum(allocation(path) for path in paths)
    measurements = {}
    def checkpoint(channel, line):
        if channel == "stdout" and line.endswith("SolidRecorded") and "pressure" not in measurements:
            size = shutil.disk_usage(root).free - floor - MIB
            assert 0 < size <= 512 * MIB
            filler(pressure, size)
            measurements["pressure"] = allocation(pressure)
        if channel == "stderr" and line.startswith("Waiting for disk space"):
            assert pressure.exists(), line
            measurements["waiting"] = line
            measurements["free_at_wait"] = shutil.disk_usage(root).free
            return True
        return False

    log, killed = execute([cli, "extract", paths[1], "-o", output, "--journal", journal,
                           "--mode", "max-space", "--adaptive", "--wait-for-space", "--keep-free",
                           str(floor), "--yes", "--checkpoint-stdio"], checkpoint)
    assert killed and "waiting" in measurements
    pressure.unlink()
    measurements["free_after_pressure_removal"] = shutil.disk_usage(root).free
    state = status(cli, journal)
    assert not state["done"] and state["solidSegments"] == 1
    after = sum(allocation(path) for path in paths)
    assert after < before
    retained = source_hashes(paths)
    published = output_hashes(output, expected)
    journal_hash = hash_file(journal)
    run(cli, "resume", journal, "--yes")
    final = status(cli, journal)
    assert final["done"] and output_hashes(output, expected) == expected
    return {"scenario": "split-solid-adaptive-wait-kill-resume", "preflight": plan,
            "source_before": source, "retained": retained, "published": published,
            "journal_sha256": journal_hash, "checkpoint": state, "final_checkpoint": final,
            "final_hashes": expected, "final_journal_sha256": hash_file(journal),
            "source_allocation_released_at_kill": before - after, "measurements": measurements, "log": log}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    cli = args.cli.resolve(strict=True)
    cases = []
    with tempfile.TemporaryDirectory(prefix="arcsafe-integration-reference-") as folder:
        source, payload = stream_fixture(Path(folder), "zip", 96)
        expected = {"payload.bin": hash_file(payload)}
        with tempfile.TemporaryDirectory(prefix="arcsafe-integration-deflate-") as case:
            result = start_case(cli, Path(case), [source], expected, ["--adaptive"], "StreamHoleZeroed")
            assert result["checkpoint"]["streamBatchEnd"] > 1
            result["scenario"] = "adaptive-deflate-group-kill-resume"
            cases.append(result)
            print("adaptive Deflate grouped restart verified", flush=True)
    with tempfile.TemporaryDirectory(prefix="arcsafe-integration-reference-") as folder:
        parts, expected, _ = make_reference(Path(folder), 25)
        with tempfile.TemporaryDirectory(prefix="arcsafe-integration-seven-") as case:
            cases.append(split_solid_wait(cli, Path(case), parts, expected))
            print("split Solid adaptive wait/kill/resume verified", flush=True)
    args.report.write_text(json.dumps({"cli_sha256": hash_file(cli), "cases": cases}, indent=2) + "\n")


if __name__ == "__main__":
    main()
