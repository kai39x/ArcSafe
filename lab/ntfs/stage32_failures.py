"""Index cold-boot failures without treating a rejected resume as a passing case."""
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
    parser.add_argument("folder", type=Path)
    args = parser.parse_args()
    rows = []
    for path in sorted(args.folder.glob("filesystem-*.json")):
        if len(path.name.split(".")) != 2:
            continue
        report = read(path)
        after = report.get("afterBoot", {})
        if not after.get("statusError"):
            continue
        before = report["before"]
        reference_path = Path(str(path) + ".reference.json")
        reference = read(reference_path)
        journal = Path(str(path) + ".cold.journal")
        raw, records, torn = frames(journal)
        assert raw[:9] == b"ARCSAFE\x14\n"
        plan = records[0][2]
        assert report["filesystem"].lower() == plan["windows_source"]["filesystem"].lower()
        assert report["referenceSha256"] == sha(reference_path) == after["guestReferenceSha256"]
        assert before["administrator"] is False and before["account"] == after["account"]
        assert report["bootBefore"]["boot"] != report["bootAfter"]["boot"]
        assert all(report["bootBefore"][key] == report["bootAfter"][key] for key in ("disk", "partition", "serial"))
        assert sha(journal) == after["journalSha256"]
        assert reference["expected"] == report["expected"]
        assert reference["sourceHashes"] == report["originalSource"]
        assert plan["entries"][0]["path"] == "second.bin"
        assert plan["entries"][0]["extent"]["header"] == reference["cuts"][0]
        record_kinds = [next(iter(record)) if isinstance(record, dict) else record for _, _, record in records[1:]]
        assert "Published" in record_kinds
        part, = reference["parts"]
        source = after["source"][part]
        length = after["storage"]["parts"][part]["length"]
        retained = str(reference["cuts"][0])
        prefix_matches = after["retainedPrefixHashes"].get(retained) == reference["prefixHashes"][retained]
        whole_matches = source == reference["prefixHashes"].get(str(length))
        assert prefix_matches, "Unexpected retained prefix corruption"
        staged = list(after["staged"].values())
        staged_matches = len(staged) == 1 and staged[0]["sha256"] == reference["expected"]["second.bin"]
        authorization = before["beforeReleaseStorage"]
        rows.append({
            "filesystem": report["filesystem"], "profile": report["profile"], "boundary": report["boundary"],
            "result": "FAIL", "boot": report["bootAfter"]["boot"], "journal_sha256": sha(journal),
            "journal_records": " ".join(record_kinds), "torn_journal_bytes": torn,
            "source_length": length, "source_sha256": source, "whole_prefix_matches": whole_matches,
            "retained_prefix_sha256": after["retainedPrefixHashes"][retained], "retained_prefix_matches": prefix_matches,
            "published": json.dumps(after["published"], sort_keys=True),
            "staged": json.dumps(after["staged"], sort_keys=True), "staged_payload_matches": staged_matches,
            "source_allocation_released_after_boot": before["initialStorage"]["allocated"] - after["storage"]["allocated"],
            "volume_free_delta_at_checkpoint_since_authorization": before["checkpointStorage"]["free"] - authorization["free"],
            "volume_free_delta_after_boot_since_authorization": after["storage"]["free"] - authorization["free"],
            "resume_refusal": after["statusError"].splitlines()[0], "report": path.name,
        })
    if rows:
        with (args.folder / "cold-failures.csv").open("w", encoding="utf-8", newline="") as stream:
            writer = csv.DictWriter(stream, fieldnames=rows[0])
            writer.writeheader()
            writer.writerows(rows)
    print(f"Indexed {len(rows)} rejected cold-boot cases")


if __name__ == "__main__":
    main()
