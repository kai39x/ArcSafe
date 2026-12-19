"""Independently check guest RAR evidence against the generated host reference."""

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


def hole(entry):
    extent = entry["extent"]
    first = (extent["data"] + MIB - 1) // MIB * MIB
    last = (extent["data"] + extent["packed"]) // MIB * MIB
    return first, max(first, last)


def chunk_holes(entry, chunks, count):
    first, last = hole(entry)
    previous = first
    result = []
    for chunk in chunks[:count]:
        end = min(last, max(first, (entry["extent"]["data"] + chunk["input"] - bool(chunk["bits"])) // MIB * MIB))
        result.append((previous, end))
        previous = end
    return result


def sparse_ranges(plan, checkpoint):
    committed, pending = [], []
    entries, streams = plan["entries"], plan.get("stream_chunks", {})
    completed = checkpoint["completed"]
    for index, entry in enumerate(entries[:completed]):
        chunks = streams.get(str(index))
        committed.extend(chunk_holes(entry, chunks, len(chunks)) if chunks else [hole(entry)])
    if completed < len(entries):
        entry = entries[completed]
        chunks = streams.get(str(completed))
        count = checkpoint.get("streamChunks", 0)
        if chunks:
            if checkpoint.get("streamPending"):
                authorized = checkpoint.get("streamBatchEnd") or count + 1
            else:
                authorized = count
            ranges = chunk_holes(entry, chunks, authorized)
            committed.extend(ranges[:count])
            pending.extend(ranges[count:])
        if checkpoint.get("pending") == "Published":
            pending.append(hole(entry))
    return committed, pending


def compare_source(fixtures, report, stage, journal, cold_copy):
    state = report[stage]
    status = state["verifiedCheckpoint"] if stage == "afterBoot" else state["checkpoint"]
    manifest = read(fixtures / "manifest.json")
    assert set(state["source"]) == set(manifest["parts"])
    assert set(state["storage"]["parts"]) == set(manifest["parts"])
    raw, records, torn = frames(journal)
    assert raw[:9] == b"ARCSAFE\x0e\n"
    assert sha(raw) == state["journalSha256"]
    if stage == "final":
        assert not torn and records[-1][2] == "Done" and status["done"]
        assert state["output"] == manifest["expected"]
    else:
        assert all(manifest["expected"][key] == value for key, value in state["published"].items())
    plan = records[0][2]
    total_allocation = 0
    checked = {}
    missing = False
    for part in manifest["parts"]:
        source = (fixtures / part).read_bytes()
        assert sha(source) == manifest["sourceHashes"][part]
        info = state["storage"]["parts"][part]
        actual = state["source"][part]
        if info is None:
            assert report["profile"].startswith("split-") and actual is None
            missing = True
            checked[part] = None
            continue
        assert not missing and 0 <= info["length"] <= len(source)
        total_allocation += info["allocated"]
        if report["profile"].startswith("split-"):
            expected = sha(source[:info["length"]])
            assert expected == actual, f"Retained RAR prefix differs: {part}"
        else:
            assert info["length"] == len(source)
            committed, pending = sparse_ranges(plan, status)
            expected_bytes = bytearray(source)
            for start, end in committed:
                expected_bytes[start:end] = b"\0" * (end - start)
            expected = sha(expected_bytes)
            if actual != expected and pending:
                for start, end in pending:
                    expected_bytes[start:end] = b"\0" * (end - start)
                expected = sha(expected_bytes)
                if actual != expected:
                    if cold_copy is None:
                        return None
                    recovered = cold_copy.read_bytes()
                    assert sha(recovered) == actual and len(recovered) == len(source)
                    # An unrecorded release can persist only partially. Every byte
                    # outside the authorized range must still match exactly.
                    normalized = bytearray(recovered)
                    for start, end in pending:
                        assert all(a == 0 or a == b for a, b in zip(recovered[start:end], source[start:end]))
                        normalized[start:end] = b"\0" * (end - start)
                    assert normalized == expected_bytes
                    expected = actual
            assert expected == actual, f"Stored RAR bytes differ: {part}"
        checked[part] = actual
    assert total_allocation == state["storage"]["allocated"]
    released = report["before"]["initialStorage"]["allocated"] - total_allocation
    if stage == "final" or report["boundary"] in ("CutRecorded", "PartDeleted", "HoleRecorded", "StreamChunkRecorded"):
        assert released > 0, "Recorded release failed to return physical allocation"
    if stage == "final" and report["profile"].startswith("split-"):
        assert checked[manifest["parts"][0]] is not None
        assert all(checked[p] is None for p in manifest["parts"][1:])
    return {"source_sha256": checked, "allocation_released_bytes": released,
            "volume_free_delta_bytes": state["storage"]["free"] - report["before"]["initialStorage"]["free"],
            "journal_sha256": sha(raw), "torn_journal_bytes": torn}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fixtures", type=Path)
    parser.add_argument("report", type=Path)
    parser.add_argument("stage", choices=("afterBoot", "final"))
    parser.add_argument("--cold-copy", type=Path)
    args = parser.parse_args()
    report = read(args.report)
    assert report["before"]["administrator"] is False
    assert report["before"]["account"].endswith("\\ArcSafeWorker")
    assert report["afterBoot"]["account"] == report["before"]["account"]
    assert report["bootBefore"]["boot"] != report["bootAfter"]["boot"]
    assert all(report["bootBefore"][key] == report["bootAfter"][key] for key in ("disk", "partition", "serial"))
    assert sha((args.fixtures / "manifest.json").read_bytes()) == report["referenceSha256"] == report["afterBoot"]["guestReferenceSha256"]
    suffix = "cold" if args.stage == "afterBoot" else "final"
    result = compare_source(args.fixtures, report, args.stage, Path(str(args.report) + f".{suffix}.journal"), args.cold_copy)
    if result is None:
        print("Partial authorized sparse range: need independent cold source copy")
        return 2
    output = Path(str(args.report) + f".{suffix}.validation.json")
    output.write_text(json.dumps(result, indent=2), encoding="utf-8")
    print(f"{suffix} reference verified; {result['allocation_released_bytes']} source allocation bytes released")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
