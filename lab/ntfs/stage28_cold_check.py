"""Independently check an AES ZIP VM cold boot against its generated host fixture."""

import argparse
import hashlib
import json
from pathlib import Path

from verification import frames
from vm_fixtures import FIXTURE_PASSWORD


def read(path):
    return json.loads(path.read_text(encoding="utf-8-sig"))


def sha(data):
    return hashlib.sha256(data).hexdigest()


def check(fixtures, report_path, stage):
    report = read(report_path)
    state = report[stage]
    manifest = read(fixtures / "manifest.json")
    assert report["phase"] == manifest["phase"] == 28
    assert report["before"]["administrator"] is False
    assert report["before"]["account"].endswith("\\ArcSafeWorker")
    assert report["afterBoot"]["account"] == report["before"]["account"]
    assert report["bootBefore"]["boot"] != report["bootAfter"]["boot"]
    assert all(report["bootBefore"][k] == report["bootAfter"][k] for k in ("disk", "partition", "serial"))
    assert sha((fixtures / "manifest.json").read_bytes()) == report["referenceSha256"] == report["afterBoot"]["guestReferenceSha256"]
    suffix = "cold" if stage == "afterBoot" else "final"
    raw, records, torn = frames(Path(str(report_path) + f".{suffix}.journal"))
    assert raw[:9] == b"ARCSAFE\x10\n" and FIXTURE_PASSWORD.encode() not in raw
    assert sha(raw) == state["journalSha256"]
    plan = records[0][2]
    assert plan["encrypted"] and plan["options"]["encrypted_zip"] and plan["zip_aes"]
    entries = plan["entries"]
    assert set(x["path"] for x in entries) == set(manifest["expected"])
    status = state["verifiedCheckpoint"] if stage == "afterBoot" else state["checkpoint"]
    published = state["published"] if stage == "afterBoot" else state["output"]
    assert all(manifest["expected"][name] == digest for name, digest in published.items())
    assert all(entry["path"] in published for entry in entries[:status["completed"]])
    assert set(state["source"]) == set(state["storage"]["parts"]) == set(manifest["parts"])
    total_allocation = total_length = 0
    shortened = False
    for part in manifest["parts"]:
        original = (fixtures / part).read_bytes()
        assert sha(original) == manifest["sourceHashes"][part]
        info = state["storage"]["parts"][part]
        if info is None:
            assert state["source"][part] is None and part != manifest["parts"][0]
            shortened = True
            continue
        length = info["length"]
        assert 0 <= length <= len(original)
        assert not shortened or length == 0
        assert sha(original[:length]) == state["source"][part], f"Retained encrypted prefix differs: {part}"
        shortened |= length < len(original)
        total_length += length
        total_allocation += info["allocated"]
    assert total_allocation == state["storage"]["allocated"]
    initial = report["before"]["initialStorage"]
    released = initial["allocated"] - total_allocation
    if stage == "final":
        assert not torn and records[-1][2] == "Done" and status["done"]
        assert published == manifest["expected"] and total_length == total_allocation == 0
        assert state["source"][manifest["parts"][0]] == sha(b"")
        assert all(state["source"][p] is None for p in manifest["parts"][1:])
    elif report["boundary"] == "CutRecorded":
        assert status["completed"] == report["occurrence"]
        assert total_length == status["recordedLength"] and released > 0
    elif report["boundary"] == "PartDeleted":
        assert released > 0 and any(state["source"][p] is None for p in manifest["parts"][1:])
    result = {"source_sha256": state["source"], "journal_sha256": sha(raw), "torn_journal_bytes": torn,
              "source_length": total_length, "allocation_released_bytes": released,
              "volume_free_delta_bytes": state["storage"]["free"] - initial["free"]}
    Path(str(report_path) + f".{suffix}.validation.json").write_text(json.dumps(result, indent=2), encoding="utf-8")
    print(f"{suffix}: authenticated layout and retained bytes verified; {released} source allocation bytes released")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fixtures", type=Path)
    parser.add_argument("report", type=Path)
    parser.add_argument("stage", choices=("afterBoot", "final"))
    args = parser.parse_args()
    check(args.fixtures, args.report, args.stage)
