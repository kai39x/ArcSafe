"""Cross-check and index the stage 30 guest power-off evidence."""
import argparse
import csv
import hashlib
import json
from pathlib import Path

from single_compressed import POINTS
from verification import frames

CODECS = ("gz", "bz2", "xz", "zst")


def read(path):
    return json.loads(path.read_text(encoding="utf-8-sig"))


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def expected_cases():
    return {(f"file-{codec}-multi", point, occurrence)
            for codec in CODECS for point, occurrence in POINTS} | {
        (f"file-{codec}-single", point, 1)
        for codec in CODECS for point in ("Published", "HoleZeroed")
    }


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
        path = root / f"{label}.json"
        case = read(path)
        ref_path = Path(str(path) + ".reference.json")
        reference = read(ref_path)
        before, after, final = case["before"], case["afterBoot"], case["final"]
        cold = Path(str(path) + ".cold.journal")
        final_journal = Path(str(path) + ".final.journal")
        cv = read(Path(str(path) + ".cold.validation.json"))
        fv = read(Path(str(path) + ".final.validation.json"))
        assert case["phase"] == 30 and case["vmId"] == progress["id"]
        assert case["referenceSha256"] == sha(ref_path) == after["guestReferenceSha256"]
        assert reference["expected"] == case["expected"] and reference["sourceHashes"] == case["originalSource"]
        assert case["bootBefore"]["boot"] != case["bootAfter"]["boot"]
        assert all(case["bootBefore"][k] == case["bootAfter"][k] for k in ("disk", "partition", "serial"))
        assert before["cliSha256"] == cli_hash and before["administrator"] is False
        assert before["account"].endswith("\\ArcSafeWorker") and after["account"] == before["account"]
        assert final["checkpoint"]["done"] and final["output"] == case["expected"]
        assert cv["source_sha256"] == after["source"] and fv["source_sha256"] == final["source"]
        assert sha(cold) == after["journalSha256"] == cv["journal_sha256"]
        assert sha(final_journal) == final["journalSha256"] == fv["journal_sha256"]
        raw, cold_records, torn = frames(cold)
        final_raw, final_records, final_torn = frames(final_journal)
        assert raw[:9] == final_raw[:9] == b"ARCSAFE\x12\n"
        assert not final_torn and final_records[-1][2] == "Done"
        assert torn == cv["torn_journal_bytes"]
        assert fv["verified_output_prefix_sha256"] == reference["expected"]["disk.img"]
        initial = before["initialStorage"]
        assert cv["allocation_released_bytes"] == initial["allocated"] - after["storage"]["allocated"]
        assert fv["allocation_released_bytes"] == initial["allocated"] - final["storage"]["allocated"]
        assert cv["volume_free_delta_bytes"] == after["storage"]["free"] - initial["free"]
        rows.append({
            "profile": case["profile"], "boundary": case["boundary"], "occurrence": case["occurrence"],
            "boot_utc": case["bootAfter"]["boot"], "cold_journal_sha256": sha(cold),
            "final_journal_sha256": sha(final_journal), "cold_torn_bytes": torn,
            "cold_complete_records": len(cold_records) - 1,
            "source_allocated_initial": initial["allocated"],
            "source_allocated_at_cut": before["checkpointStorage"]["allocated"],
            "source_allocated_after_boot": after["storage"]["allocated"],
            "source_allocation_released_after_boot": cv["allocation_released_bytes"],
            "source_allocation_released_since_authorization": cv["allocation_released_since_authorization_bytes"],
            "volume_free_delta_after_boot": cv["volume_free_delta_bytes"],
            "volume_free_delta_since_authorization": cv["volume_free_delta_since_authorization_bytes"],
            "source_allocation_released_final": fv["allocation_released_bytes"],
            "pending_bytes": cv["pending_bytes"], "committed_ranges": json.dumps(cv["committed_ranges"]),
            "pending_ranges": json.dumps(cv["pending_ranges"]),
            "verified_prefix_bytes": cv["verified_output_prefix_bytes"],
            "verified_prefix_sha256": cv["verified_output_prefix_sha256"],
            "remaining_source_sha256": json.dumps(after["source"], sort_keys=True),
            "published_sha256": json.dumps(after["published"], sort_keys=True),
            "verified_checkpoint": json.dumps(after["verifiedCheckpoint"], sort_keys=True),
            "staged": json.dumps(after["staged"], sort_keys=True),
            "final_output_sha256": json.dumps(final["output"], sort_keys=True),
            "final_source_sha256": json.dumps(final["source"], sort_keys=True), "report": path.name,
        })
    if args.require_complete:
        expected = expected_cases()
        assert len(rows) == progress["total"] == len(expected) == 64
        assert {(row["profile"], row["boundary"], row["occurrence"]) for row in rows} == expected
    if rows:
        with (root / "boot-hashes.csv").open("w", encoding="utf-8", newline="") as stream:
            writer = csv.DictWriter(stream, fieldnames=rows[0].keys())
            writer.writeheader()
            writer.writerows(rows)
    print(f"Verified {len(rows)}/{progress['total']} single compressed file guest hard-power-off cases")


if __name__ == "__main__":
    main()
