"""Cross-check host copies of cold/final journals and per-boot SHA-256 evidence."""

import argparse
import csv
import hashlib
import json
from pathlib import Path

from verification import frames


def read(path):
    return json.loads(path.read_text(encoding="utf-8-sig"))


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("cli", type=Path)
    parser.add_argument("--require-complete", action="store_true")
    args = parser.parse_args()
    root = args.directory
    cli_hash = sha(args.cli)
    disk = read(root / "disk-full-1.json")
    assert disk["cli_sha256"] == cli_hash
    assert [case["phase"] for case in disk["cases"]] == [23, 24, 25, 26]
    for case in disk["cases"]:
        assert case["measurements"]["free"] == 0 and case["final_status"]["done"]
    progress = read(root / "vm-progress.json")
    rows = []
    for label in progress["passed"]:
        report = root / f"{label}.json"
        case = read(report)
        before, after = case["bootBefore"], case["bootAfter"]
        assert before["boot"] != after["boot"]
        assert all(before[key] == after[key] for key in ("disk", "partition", "serial"))
        assert case["before"]["cliSha256"] == cli_hash
        assert case["before"]["administrator"] is False
        assert case["before"]["account"].endswith("\\ArcSafeWorker")
        assert case["afterBoot"]["account"] == case["before"]["account"]
        assert case["final"]["output"] == case["expected"] and case["final"]["checkpoint"]["done"]
        assert all(case["expected"][name] == value for name, value in case["afterBoot"]["published"].items())
        assert set(case["afterBoot"]["source"]) == set(case["originalSource"])
        assert all(case["afterBoot"]["source"].values())
        phase, point, occurrence = case["phase"], case["boundary"], case["occurrence"]
        authorization = {23: 2, 24: 1, 25: 3, 26: 1}[phase]
        before_first_release = (
            (point in ("JournalMidWrite", "JournalAfterSync") and occurrence == authorization)
            or point in ("BeforeHole", "StreamSparseMarked", "SolidSparseMarked")
        )
        if before_first_release:
            assert case["afterBoot"]["source"] == case["originalSource"]
        checkpoint = case["afterBoot"]["verifiedCheckpoint"]
        release_completion = authorization + 1
        pending_authorization = (
            point == "JournalAfterSync" and occurrence == authorization
            or point in ("BeforeHole", "HoleZeroed", "StreamSparseMarked", "StreamHoleZeroed",
                         "SolidSparseMarked", "SolidPartZeroed")
            or point == "JournalMidWrite" and occurrence == release_completion
        )
        if pending_authorization:
            if phase == 23:
                assert checkpoint["pending"] == "Published"
            elif phase == 25:
                assert checkpoint["solidPending"]
            else:
                assert checkpoint["streamPending"] and checkpoint["streamOutputBytes"] > 0
                if phase == 26:
                    assert checkpoint["streamBatchEnd"] > 1
        if point in ("HoleRecorded", "StreamChunkRecorded", "SolidRecorded",
                     "StageWriting", "StreamBatchWriting"):
            assert checkpoint["recordedHoleBytes"] > 0
            if phase == 23:
                assert checkpoint["completed"] >= 1
            elif phase == 25:
                assert checkpoint["solidSegments"] >= 1
            else:
                assert checkpoint["streamChunks"] >= 1 and checkpoint["streamOutputBytes"] > 0
        cold = Path(str(report) + ".cold.journal")
        final = Path(str(report) + ".final.journal")
        assert sha(cold) == case["afterBoot"]["journalSha256"]
        assert sha(final) == case["final"]["journalSha256"]
        _, cold_records, torn = frames(cold)
        _, final_records, final_torn = frames(final)
        assert not final_torn and final_records[-1][2] == "Done"
        rows.append({
            "phase": case["phase"], "boundary": case["boundary"], "occurrence": case["occurrence"],
            "boot_utc": after["boot"], "cold_journal_sha256": sha(cold),
            "final_journal_sha256": sha(final), "cold_torn_bytes": torn,
            "cold_complete_records": len(cold_records) - 1,
            "remaining_source_sha256": json.dumps(case["afterBoot"]["source"], sort_keys=True),
            "published_sha256": json.dumps(case["afterBoot"]["published"], sort_keys=True),
            "staged": json.dumps(case["afterBoot"]["staged"], sort_keys=True),
            "final_output_sha256": json.dumps(case["final"]["output"], sort_keys=True),
            "guest_reference_matched": case.get("referenceSha256") == case["afterBoot"].get("guestReferenceSha256"),
            "report": report.name,
        })
    if args.require_complete:
        assert len(rows) == progress["total"]
    if rows:
        with (root / "boot-hashes.csv").open("w", encoding="utf-8", newline="") as stream:
            writer = csv.DictWriter(stream, fieldnames=rows[0].keys())
            writer.writeheader()
            writer.writerows(rows)
    print(f"Physical disk-full: 4/4; guest evidence verified: {len(rows)}/{progress['total']}")


if __name__ == "__main__":
    main()
