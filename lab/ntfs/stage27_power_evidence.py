"""Summarize completed phase 27 guest hard-power-off checks and journal evidence."""

import argparse
import csv
import hashlib
import json
from pathlib import Path

from verification import frames


def read(path):
    return json.loads(path.read_text(encoding="utf-8-sig"))


def sha(path):
    with path.open("rb") as data:
        return hashlib.file_digest(data, "sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("cli", type=Path)
    parser.add_argument("--require-complete", action="store_true")
    args = parser.parse_args()
    root = args.directory
    progress = read(root / "vm-progress.json")
    cli_hash = sha(args.cli)
    rows = []
    for label in progress["passed"]:
        report = root / f"{label}.json"
        case = read(report)
        before, after, final = case["before"], case["afterBoot"], case["final"]
        cold = Path(str(report) + ".cold.journal")
        final_journal = Path(str(report) + ".final.journal")
        cold_validation = read(Path(str(report) + ".cold.validation.json"))
        final_validation = read(Path(str(report) + ".final.validation.json"))
        assert case["phase"] == 27 and case["vmId"] == progress["id"]
        assert case["bootBefore"]["boot"] != case["bootAfter"]["boot"]
        assert all(case["bootBefore"][key] == case["bootAfter"][key] for key in ("disk", "partition", "serial"))
        assert before["cliSha256"] == cli_hash and before["administrator"] is False
        assert before["account"].endswith("\\ArcSafeWorker") and after["account"] == before["account"]
        assert case["referenceSha256"] == after["guestReferenceSha256"]
        assert final["output"] == case["expected"] and final["checkpoint"]["done"]
        assert all(case["expected"][name] == value for name, value in after["published"].items())
        assert cold_validation["source_sha256"] == after["source"]
        assert final_validation["source_sha256"] == final["source"]
        assert sha(cold) == after["journalSha256"] == cold_validation["journal_sha256"]
        assert sha(final_journal) == final["journalSha256"] == final_validation["journal_sha256"]
        _, cold_records, torn = frames(cold)
        _, final_records, final_torn = frames(final_journal)
        assert not final_torn and final_records[-1][2] == "Done"
        initial = before["initialStorage"]
        assert cold_validation["allocation_released_bytes"] == initial["allocated"] - after["storage"]["allocated"]
        assert final_validation["allocation_released_bytes"] == initial["allocated"] - final["storage"]["allocated"]
        rows.append({
            "profile": case["profile"], "boundary": case["boundary"], "occurrence": case["occurrence"],
            "boot_utc": case["bootAfter"]["boot"], "cold_journal_sha256": sha(cold),
            "final_journal_sha256": sha(final_journal), "cold_torn_bytes": torn,
            "cold_complete_records": len(cold_records) - 1,
            "source_allocated_initial": initial["allocated"],
            "source_allocated_at_cut": before["checkpointStorage"]["allocated"],
            "source_allocated_after_boot": after["storage"]["allocated"],
            "source_allocation_released_after_boot": cold_validation["allocation_released_bytes"],
            "volume_free_delta_after_boot": cold_validation["volume_free_delta_bytes"],
            "source_allocation_released_final": final_validation["allocation_released_bytes"],
            "remaining_source_sha256": json.dumps(after["source"], sort_keys=True),
            "published_sha256": json.dumps(after["published"], sort_keys=True),
            "verified_checkpoint": json.dumps(after["verifiedCheckpoint"], sort_keys=True),
            "staged": json.dumps(after["staged"], sort_keys=True),
            "final_output_sha256": json.dumps(final["output"], sort_keys=True),
            "final_source_sha256": json.dumps(final["source"], sort_keys=True), "report": report.name,
        })
    if args.require_complete:
        expected = {("split-stored", p, 1) for p in ("StageWriting", "JournalMidWrite", "Published", "BeforeTruncate", "PartTruncated", "PartSynced", "CutSynced", "CutRecorded", "PartDeleted")}
        expected |= {("split-compressed", p, n) for _, p, n in expected.copy()}
        expected |= {("split-stored", "CutRecorded", 2), ("split-compressed", "CutRecorded", 2)}
        expected |= {("stored-hole", p, 1) for p in ("Published", "BeforeHole", "HoleZeroed", "HoleSynced", "HoleRecorded")}
        expected |= {("stored-stream", p, 1) for p in ("StreamChunkReady", "StreamHoleZeroed", "StreamChunkRecorded")}
        expected.add(("stored-adaptive", "StreamChunkRecorded", 1))
        assert len(rows) == progress["total"] == len(expected) == 29
        assert {(row["profile"], row["boundary"], row["occurrence"]) for row in rows} == expected
    if rows:
        with (root / "boot-hashes.csv").open("w", encoding="utf-8", newline="") as stream:
            writer = csv.DictWriter(stream, fieldnames=rows[0].keys())
            writer.writeheader()
            writer.writerows(rows)
    print(f"Verified {len(rows)}/{progress['total']} guest hard-power-off cases")


if __name__ == "__main__":
    main()
