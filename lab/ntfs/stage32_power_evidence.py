"""Cross-check and index the stage 32 guest hard-power-off evidence."""
import argparse
import csv
import hashlib
import json
from pathlib import Path

from verification import frames

PROFILES = ("filesystem-zip", "filesystem-zip64")
POINTS = ("StageWriting", "Renamed", "Published", "BeforeTruncate", "Truncated",
          "BeforeAllocation", "CutSynced", "CutRecorded")
CASES = {(profile, point, occurrence) for profile in PROFILES for point in POINTS for occurrence in (1, 2)} | {
    (profile, "JournalMidWrite", frame) for profile in PROFILES for frame in (2, 3, 5, 6)}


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
    progress = read(root / "vm-progress.json")
    cli_hash = sha(args.cli)
    rows = []
    keys = set()
    boots = set()
    for label in progress["passed"]:
        path = root / f"{label}.json"
        case = read(path)
        reference_path = Path(str(path) + ".reference.json")
        reference = read(reference_path)
        before, after, final = case["before"], case["afterBoot"], case["final"]
        cold = Path(str(path) + ".cold.journal")
        final_journal = Path(str(path) + ".final.journal")
        cv = read(Path(str(path) + ".cold.validation.json"))
        fv = read(Path(str(path) + ".final.validation.json"))
        key = (case["profile"], case["boundary"], case["occurrence"])
        assert key in CASES and key not in keys
        keys.add(key)
        assert case["phase"] == 32 and case["vmId"] == progress["id"]
        assert case["referenceSha256"] == sha(reference_path) == after["guestReferenceSha256"]
        assert reference["expected"] == case["expected"] and reference["sourceHashes"] == case["originalSource"]
        boot = case["bootAfter"]["boot"]
        assert boot != case["bootBefore"]["boot"] and boot not in boots
        boots.add(boot)
        assert all(case["bootAfter"][k] == case["bootBefore"][k] for k in ("disk", "partition", "serial"))
        assert case["filesystem"].lower() == case["bootBefore"]["filesystem"].lower() == case["bootAfter"]["filesystem"].lower()
        assert before["cliSha256"] == cli_hash and before["administrator"] is False
        assert before["account"].endswith("\\ArcSafeWorker") and after["account"] == before["account"]
        assert final["checkpoint"]["done"] and final["output"] == case["expected"]
        assert cv["source_sha256"] == after["source"] and fv["source_sha256"] == final["source"]
        assert cv["published_sha256"] == after["published"] and fv["published_sha256"] == final["output"]
        assert not after.get("statusError")
        if not cv.get("whole_source_matches_reference", True):
            assert after["verifiedCheckpoint"]["pending"] == "Published"
            retained = str(cv["retained_verified_length"])
            assert cv["retained_prefix_sha256"] == reference["prefixHashes"][retained] == after["retainedPrefixHashes"][retained]
        assert sha(cold) == after["journalSha256"] == cv["journal_sha256"]
        assert sha(final_journal) == final["journalSha256"] == fv["journal_sha256"]
        raw, cold_records, torn = frames(cold)
        final_raw, final_records, final_torn = frames(final_journal)
        magic = b"ARCSAFE\x14\n"
        assert raw[:9] == final_raw[:9] == magic
        assert not final_torn and final_records[-1][2] == "Done" and torn == cv["torn_journal_bytes"]
        initial = before["initialStorage"]
        assert cv["allocation_released_bytes"] == initial["allocated"] - after["storage"]["allocated"]
        assert fv["allocation_released_bytes"] == initial["allocated"] - final["storage"]["allocated"]
        assert cv["volume_free_delta_bytes"] == after["storage"]["free"] - initial["free"]
        rows.append({"filesystem": case["filesystem"], "profile": key[0], "boundary": key[1], "occurrence": key[2], "boot_utc": boot,
                     "cold_journal_sha256": sha(cold), "final_journal_sha256": sha(final_journal),
                     "cold_torn_bytes": torn, "cold_complete_records": len(cold_records) - 1,
                     "source_allocated_initial": initial["allocated"],
                     "source_allocated_at_cut": before["checkpointStorage"]["allocated"],
                     "source_allocated_after_boot": after["storage"]["allocated"],
                     "volume_free_delta_at_checkpoint_since_authorization": (
                         before["checkpointStorage"]["free"] - before["beforeReleaseStorage"]["free"]
                         if before.get("beforeReleaseStorage") else None),
                     "source_allocation_released_at_checkpoint_since_authorization": (
                         before["beforeReleaseStorage"]["allocated"] - before["checkpointStorage"]["allocated"]
                         if before.get("beforeReleaseStorage") else None),
                     "deferred_space_samples": json.dumps(before.get("deferredStorage", []), sort_keys=True),
                     "source_allocation_released_after_boot": cv["allocation_released_bytes"],
                     "volume_free_delta_after_boot": cv["volume_free_delta_bytes"],
                     "source_allocation_released_since_authorization": cv.get("allocation_released_since_authorization_bytes"),
                     "volume_free_delta_since_authorization": cv.get("volume_free_delta_since_authorization_bytes"),
                     "source_allocation_released_final": fv["allocation_released_bytes"],
                     "source_length_after_boot": cv["source_length"],
                     "whole_source_matches_reference": cv.get("whole_source_matches_reference", True),
                     "retained_verified_length": cv.get("retained_verified_length", cv["source_length"]),
                     "retained_prefix_sha256": cv.get("retained_prefix_sha256"),
                     "remaining_source_sha256": json.dumps(after["source"], sort_keys=True),
                     "published_sha256": json.dumps(after["published"], sort_keys=True),
                     "verified_checkpoint": json.dumps(after["verifiedCheckpoint"], sort_keys=True),
                     "staged": json.dumps(cv["staged_checks"], sort_keys=True),
                     "final_output_sha256": json.dumps(final["output"], sort_keys=True),
                     "final_source_sha256": json.dumps(final["source"], sort_keys=True), "report": path.name})
    if args.require_complete:
        assert len(rows) == progress["total"] == len(CASES) == 40 and keys == CASES
    if rows:
        for name, selected in (("boot-hashes.csv", rows), ("recorded-cuts.csv", [r for r in rows if r["boundary"] == "CutRecorded"])):
            with (root / name).open("w", encoding="utf-8", newline="") as stream:
                writer = csv.DictWriter(stream, fieldnames=rows[0].keys())
                writer.writeheader()
                writer.writerows(selected)
    print(f"Verified {len(rows)}/{progress['total']} stage 32 guest hard-power-off cases")


if __name__ == "__main__":
    main()
