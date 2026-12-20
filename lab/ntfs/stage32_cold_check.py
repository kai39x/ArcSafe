"""Check each cold boot against the independent generated ZIP/ZIP64 filesystem reference."""
import argparse
import hashlib
import json
from pathlib import Path

from verification import frames


def read(path):
    return json.loads(path.read_text(encoding="utf-8-sig"))


def sha(data):
    return hashlib.sha256(data).hexdigest()


def check(fixtures, report_path, stage):
    report = read(report_path)
    manifest = read(fixtures / "manifest.json")
    state = report[stage]
    after = report["afterBoot"]
    assert report["phase"] == manifest["phase"] == 32 and report["profile"] == manifest["profile"]
    assert report["before"]["administrator"] is False
    assert report["before"]["account"].endswith("\\ArcSafeWorker")
    assert after["account"] == report["before"]["account"]
    assert report["bootBefore"]["boot"] != report["bootAfter"]["boot"]
    assert all(report["bootBefore"][key] == report["bootAfter"][key] for key in ("disk", "partition", "serial"))
    assert sha((fixtures / "manifest.json").read_bytes()) == report["referenceSha256"] == after["guestReferenceSha256"]
    assert manifest["sourceHashes"] == report["originalSource"] and manifest["expected"] == report["expected"]

    part, = manifest["parts"]
    original = (fixtures / part).read_bytes()
    assert sha(original) == manifest["sourceHashes"][part]
    suffix = "cold" if stage == "afterBoot" else "final"
    raw, records, torn = frames(Path(str(report_path) + f".{suffix}.journal"))
    assert raw[:9] == b"ARCSAFE\x14\n"
    assert sha(raw) == state["journalSha256"]
    plan = records[0][2]
    assert plan["format"] == "Zip" and plan["mode"] == "MaxSpace"
    assert plan["windows_source"]["filesystem"].lower() == report["filesystem"].lower()
    assert report["bootBefore"]["filesystem"].lower() == report["filesystem"].lower()
    assert report["bootAfter"]["filesystem"].lower() == report["filesystem"].lower()
    assert any(plan["windows_source"]["file_id"]) and len(plan["windows_source"]["file_id"]) == 16
    assert plan["original"] == len(original) and not plan.get("options", {}).get("hole_punch", False)
    entries = plan["entries"]
    assert [e["path"] for e in entries] == ["second.bin", "first.bin"]
    assert [e["extent"]["header"] for e in entries] == manifest["cuts"]
    assert [e["extent"]["method"] for e in entries] == [8, 0]

    completed = 0
    pending = None
    done = False
    for _, _, record in records[1:]:
        assert not done
        if record == "Done":
            assert completed == len(entries) and pending is None
            done = True
        elif "Staged" in record:
            assert pending is None and record["Staged"]["index"] == completed
            pending = "Staged"
        elif "Published" in record:
            assert pending == "Staged" and record["Published"]["index"] == completed
            pending = "Published"
        elif "Retry" in record:
            assert pending == "Staged" and record["Retry"]["index"] == completed
            pending = None
        elif "Cut" in record:
            cut = record["Cut"]
            assert pending == "Published" and cut["index"] == completed
            assert cut["end"] == manifest["cuts"][completed]
            completed += 1
            pending = None
        else:
            raise AssertionError(f"Unexpected stage 32 journal record: {record}")
    recorded_length = len(original) if completed == 0 else manifest["cuts"][completed - 1]
    status = state["verifiedCheckpoint"] if stage == "afterBoot" else state["checkpoint"]
    assert status["completed"] == completed and status["pending"] == pending
    assert status["recordedLength"] == recorded_length and status["done"] == done
    assert status["index"] == (completed if pending else None)

    published = state["published"] if stage == "afterBoot" else state["output"]
    assert all(manifest["expected"][name] == digest for name, digest in published.items())
    required = completed + int(pending == "Published")
    assert all(entry["path"] in published for entry in entries[:required])
    info = state["storage"]["parts"][part]
    length = info["length"]
    allowed_lengths = {recorded_length}
    if pending == "Published":
        allowed_lengths.add(manifest["cuts"][completed])
    full_matches = length in allowed_lengths and sha(original[:length]) == state["source"][part]
    retained_verified = length
    if full_matches:
        assert state["source"][part] == manifest["prefixHashes"][str(length)]
    else:
        assert stage == "afterBoot" and pending == "Published"
        target = manifest["cuts"][completed]
        assert target <= length <= recorded_length
        assert state["retainedPrefixHashes"][str(target)] == manifest["prefixHashes"][str(target)] == sha(original[:target])
        retained_verified = target
    allocation = info["allocated"]
    assert allocation == state["storage"]["allocated"]
    initial = report["before"]["initialStorage"]
    released = initial["allocated"] - allocation
    assert released >= 0

    staged_checks = {}
    if stage == "afterBoot":
        for name, staged in state["staged"].items():
            assert completed < len(entries)
            payload = (fixtures / "inputs" / entries[completed]["path"]).read_bytes()
            assert sha(payload) == manifest["expected"][entries[completed]["path"]]
            assert 0 <= staged["length"] <= len(payload)
            matches = sha(payload[:staged["length"]]) == staged["sha256"]
            # A mid-write staging file is scratch data. Only a journaled
            # staged payload used for publication must be complete and valid.
            if pending == "Staged" and entries[completed]["path"] not in published:
                assert matches and staged["length"] == len(payload)
            staged_checks[name] = {**staged, "reference_prefix_matches": matches}
        if report["boundary"] in ("CutSynced", "CutRecorded"):
            occurrence = report["occurrence"]
            assert length == manifest["cuts"][occurrence - 1]
            assert released > 0 and allocation == report["before"]["checkpointStorage"]["allocated"]
            authorization = report["before"]["beforeReleaseStorage"]
            assert authorization["allocated"] > allocation
            assert state["storage"]["free"] > authorization["free"]
            if report["boundary"] == "CutRecorded":
                assert completed == occurrence and pending is None
            else:
                assert completed == occurrence - 1 and pending == "Published"
    else:
        assert not torn and done and records[-1][2] == "Done"
        assert published == manifest["expected"] and length == manifest["cuts"][-1]
        assert allocation == 0

    result = {"source_sha256": state["source"], "journal_sha256": sha(raw), "torn_journal_bytes": torn,
              "source_length": length, "whole_source_matches_reference": full_matches,
              "retained_verified_length": retained_verified,
              "retained_prefix_sha256": sha(original[:retained_verified]),
              "allocation_released_bytes": released,
              "volume_free_delta_bytes": state["storage"]["free"] - initial["free"],
              "published_sha256": published, "checkpoint": status, "staged_checks": staged_checks}
    if report["before"].get("beforeReleaseStorage"):
        authorization = report["before"]["beforeReleaseStorage"]
        result["volume_free_delta_since_authorization_bytes"] = state["storage"]["free"] - authorization["free"]
        result["allocation_released_since_authorization_bytes"] = authorization["allocated"] - allocation
    Path(str(report_path) + f".{suffix}.validation.json").write_text(json.dumps(result, indent=2), encoding="utf-8")
    print(f"{suffix}: source prefix, journal and outputs verified; {released} source allocation bytes released")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fixtures", type=Path)
    parser.add_argument("report", type=Path)
    parser.add_argument("stage", choices=("afterBoot", "final"))
    args = parser.parse_args()
    check(args.fixtures, args.report, args.stage)
