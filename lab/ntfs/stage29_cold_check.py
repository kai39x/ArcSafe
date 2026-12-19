"""Independently verify compressed TAR source ranges and journal after a guest boot."""

import argparse
import hashlib
import json
from pathlib import Path

from verification import frames

MIB = 1024 * 1024


def read(path):
    return json.loads(path.read_text(encoding="utf-8-sig"))


def sha(data):
    return hashlib.sha256(data).hexdigest()


def zero_ranges(data, ranges):
    for start, end in ranges:
        data[start:end] = bytes(end - start)


def verify_layout(plan, manifest, original_length):
    formats = {"gz": "TarGzip", "bz2": "TarBzip2", "xz": "TarXz", "zst": "TarZstd"}
    assert plan["mode"] == "MaxSpace" and plan["format"] == formats[manifest["codec"]]
    assert plan["options"]["hole_punch"] and plan["original"] == original_length
    entries = plan["entries"]
    assert [entry["path"] for entry in entries] == list(manifest["expected"])
    groups = plan["solid_segments"]
    assert len(groups) == (1 if manifest["layout"] == "single" else 3)
    assert groups[0]["holes"][0][0] == 0
    next_entry = previous_end = 0
    for group in groups:
        assert group["first"] == next_entry < group["last"] <= len(entries)
        assert group["start"] == previous_end < group["end"] <= original_length
        low = (group["start"] + MIB - 1) // MIB * MIB
        high = group["end"] // MIB * MIB
        assert group["holes"] == ([[low, high]] if low < high else [])
        assert len(group["hashes"]) == group["last"] - group["first"]
        next_entry = group["last"]
        previous_end = group["end"]
    assert next_entry == len(entries) and previous_end == original_length
    return groups


def check(fixtures, path, stage, cold_copy):
    report = read(path)
    manifest = read(fixtures / "manifest.json")
    state = report[stage]
    assert report["phase"] == manifest["phase"] == 29
    assert report["before"]["administrator"] is False
    assert report["before"]["account"].endswith("\\ArcSafeWorker")
    assert report["afterBoot"]["account"] == report["before"]["account"]
    assert report["bootBefore"]["boot"] != report["bootAfter"]["boot"]
    assert all(report["bootBefore"][key] == report["bootAfter"][key] for key in ("disk", "partition", "serial"))
    assert sha((fixtures / "manifest.json").read_bytes()) == report["referenceSha256"] == report["afterBoot"]["guestReferenceSha256"]
    assert manifest["expected"] == report["expected"] and manifest["sourceHashes"] == report["originalSource"]
    part, = manifest["parts"]
    original = (fixtures / part).read_bytes()
    assert sha(original) == manifest["sourceHashes"][part]
    assert set(state["source"]) == set(state["storage"]["parts"]) == {part}
    assert state["storage"]["parts"][part]["length"] == len(original)
    allocated = state["storage"]["allocated"]
    assert state["storage"]["parts"][part]["allocated"] == allocated

    suffix = "cold" if stage == "afterBoot" else "final"
    raw, records, torn = frames(Path(str(path) + f".{suffix}.journal"))
    assert raw[:9] == b"ARCSAFE\x11\n" and sha(raw) == state["journalSha256"]
    groups = verify_layout(records[0][2], manifest, len(original))
    checkpoint = state["verifiedCheckpoint"] if stage == "afterBoot" else state["checkpoint"]
    assert checkpoint["compressedTar"] and checkpoint["holePunch"]
    assert checkpoint["sourceLength"] == checkpoint["recordedLength"] == len(original)
    count = checkpoint["solidSegments"]
    authorized = checkpoint["solidPending"]
    assert 0 <= count <= len(groups) and (not authorized or count < len(groups))
    assert checkpoint["solidTotalSegments"] == len(groups)
    committed = [hole for group in groups[:count] for hole in group["holes"]]
    pending = groups[count]["holes"] if authorized else []
    assert checkpoint["recordedHoleBytes"] == sum(end - start for start, end in committed)
    published = state["published"] if stage == "afterBoot" else state["output"]
    assert all(manifest["expected"][name] == value for name, value in published.items())
    required_entries = groups[count - 1]["last"] if count else 0
    if authorized:
        assert checkpoint["completed"] == groups[count]["last"]
        required_entries = groups[count]["last"]
        assert records[-1][2] == {"SolidReady": {"segment": count}}
    assert all(name in published for name in list(manifest["expected"])[:required_entries])

    expected = bytearray(original)
    zero_ranges(expected, committed)
    actual_sha = state["source"][part]
    pending_bytes = "none"
    if actual_sha == sha(expected):
        pending_bytes = "original" if pending else "none"
    else:
        assert pending, "Retained bytes differ outside an authorized release"
        zero_ranges(expected, pending)
        if actual_sha == sha(expected):
            pending_bytes = "zeroed"
        elif cold_copy is None:
            return None
        else:
            observed = cold_copy.read_bytes()
            assert len(observed) == len(original) and sha(observed) == actual_sha
            normalized = bytearray(observed)
            for start, end in pending:
                assert all(a == 0 or a == b for a, b in zip(observed[start:end], original[start:end]))
            zero_ranges(normalized, pending)
            assert normalized == expected, "Data changed outside authorized pending holes"
            pending_bytes = "partially-zeroed"
    initial = report["before"]["initialStorage"]
    released = initial["allocated"] - allocated
    ready = report["before"].get("beforeReleaseStorage")
    latest_release = ready["allocated"] - allocated if ready else None
    if stage == "final":
        assert not torn and records[-1][2] == "Done" and checkpoint["done"]
        assert count == len(groups) and not authorized and published == manifest["expected"]
        assert released > 0
    elif report["boundary"] == "SolidRecorded":
        assert count == report["occurrence"] and not authorized and released > 0
        assert latest_release is not None and latest_release > 0
    elif report["boundary"] == "SolidSynced":
        assert authorized and pending_bytes == "zeroed" and released > 0
        assert latest_release is not None and latest_release > 0
    elif report["boundary"] in ("SolidReady", "SolidSparseMarked", "SolidPartZeroed"):
        assert authorized
        if report["boundary"] != "SolidPartZeroed":
            assert pending_bytes == "original"
    result = {"source_sha256": state["source"], "journal_sha256": sha(raw), "torn_journal_bytes": torn,
              "committed_ranges": committed, "pending_ranges": pending, "pending_bytes": pending_bytes,
              "source_length": len(original), "allocation_released_bytes": released,
              "allocation_released_since_authorization_bytes": latest_release,
              "volume_free_delta_bytes": state["storage"]["free"] - initial["free"],
              "volume_free_delta_since_authorization_bytes": state["storage"]["free"] - ready["free"] if ready else None}
    Path(str(path) + f".{suffix}.validation.json").write_text(json.dumps(result, indent=2), encoding="utf-8")
    print(f"{suffix}: retained bytes and journal verified; {released} source allocation bytes released")
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fixtures", type=Path)
    parser.add_argument("report", type=Path)
    parser.add_argument("stage", choices=("afterBoot", "final"))
    parser.add_argument("--cold-copy", type=Path)
    args = parser.parse_args()
    result = check(args.fixtures, args.report, args.stage, args.cold_copy)
    if result is None:
        print("Need cold source copy for independent verification of a partially persisted hole")
        raise SystemExit(2)
