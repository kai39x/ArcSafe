"""Independently validate raw compressed-file power-loss recovery."""
import argparse
import hashlib
import json
from pathlib import Path

from verification import frames

MIB = 1024 * 1024
FORMATS = {"gz": "Gzip", "xz": "Xz", "zst": "Zstd", "bz2": "Bzip2"}


def read(path):
    return json.loads(path.read_text(encoding="utf-8-sig"))


def sha(data):
    return hashlib.sha256(data).hexdigest()


def hole_ranges(checkpoints):
    ranges = []
    start = 0
    for chunk in checkpoints:
        end = chunk["input"] // MIB * MIB
        assert end > start
        ranges.append((start, end))
        start = end
    return ranges


def journal_state(records, ranges):
    committed = 0
    authorized = False
    staged = published = done = False
    for _, _, record in records[1:]:
        if record == "Done":
            assert committed == len(ranges) and published
            done = True
        elif "ChunkReady" in record:
            assert not authorized and not staged and record["ChunkReady"] == {"index": 0, "chunk": committed}
            assert committed < len(ranges) - 1
            authorized = True
        elif "ChunkReleased" in record:
            cut = record["ChunkReleased"]
            assert authorized and cut["index"] == 0 and cut["chunk"] == committed
            committed += 1
            authorized = False
        elif "Staged" in record:
            assert not authorized and committed == len(ranges) - 1 and not staged
            assert record["Staged"]["index"] == 0
            staged = True
        elif "Published" in record:
            assert staged and not published and not authorized
            assert record["Published"]["index"] == 0
            published = authorized = True
        elif "Hole" in record:
            hole = record["Hole"]
            assert published and authorized and hole["index"] == 0
            assert (hole["start"], hole["end"]) == ranges[-1]
            committed += 1
            authorized = False
        else:
            raise AssertionError(f"Unexpected stage 30 journal record: {record}")
    return committed, authorized, staged, published, done


def check(fixtures, path, stage, cold_copy, stage_copy):
    report = read(path)
    manifest = read(fixtures / "manifest.json")
    state = report[stage]
    assert report["phase"] == manifest["phase"] == 30
    assert report["before"]["administrator"] is False
    assert report["before"]["account"].endswith("\\ArcSafeWorker")
    assert report["afterBoot"]["account"] == report["before"]["account"]
    assert report["bootBefore"]["boot"] != report["bootAfter"]["boot"]
    assert all(report["bootBefore"][key] == report["bootAfter"][key]
               for key in ("disk", "partition", "serial"))
    assert sha((fixtures / "manifest.json").read_bytes()) == report["referenceSha256"] == report["afterBoot"]["guestReferenceSha256"]
    assert manifest["expected"] == report["expected"] and manifest["sourceHashes"] == report["originalSource"]
    part, = manifest["parts"]
    original = (fixtures / part).read_bytes()
    payload = (fixtures / "expected.img").read_bytes()
    assert sha(original) == manifest["sourceHashes"][part]
    assert sha(payload) == manifest["expected"]["disk.img"]
    assert set(state["source"]) == set(state["storage"]["parts"]) == {part}
    assert state["storage"]["parts"][part]["length"] == len(original)
    allocated = state["storage"]["allocated"]
    assert state["storage"]["parts"][part]["allocated"] == allocated

    suffix = "cold" if stage == "afterBoot" else "final"
    raw, records, torn = frames(Path(str(path) + f".{suffix}.journal"))
    assert raw[:9] == b"ARCSAFE\x12\n" and sha(raw) == state["journalSha256"]
    plan = records[0][2]
    assert plan["mode"] == "MaxSpace" and plan["format"] == FORMATS[manifest["codec"]]
    assert plan["options"]["hole_punch"] and plan["original"] == len(original)
    entry, = plan["entries"]
    assert entry["path"] == "disk.img" and entry["size"] == len(payload)
    chunks = plan["stream_chunks"]["0"]
    reference = manifest["checkpoints"]
    assert [(c["input"], c["output"], c["bits"]) for c in chunks] == [
        (c["input"], c["output"], 0) for c in reference]
    assert chunks[-1]["input"] == len(original) and chunks[-1]["output"] == len(payload)
    ranges = hole_ranges(reference)
    committed, authorized, staged, published, done = journal_state(records, ranges)
    checkpoint = state["verifiedCheckpoint"] if stage == "afterBoot" else state["checkpoint"]
    assert checkpoint["holePunch"] and checkpoint["sourceLength"] == len(original)
    assert checkpoint["recordedLength"] == (0 if committed == len(ranges) else len(original))
    assert checkpoint["completed"] == int(committed == len(ranges))
    assert checkpoint["done"] == done
    assert checkpoint["recordedHoleBytes"] == sum(end - start for start, end in ranges[:committed])
    committed_ranges = ranges[:committed]
    pending_ranges = [ranges[committed]] if authorized else []

    expected = bytearray(original)
    for start, end in committed_ranges:
        expected[start:end] = bytes(end - start)
    actual_sha = state["source"][part]
    pending_bytes = "none"
    if stage == "afterBoot":
        observed = cold_copy.read_bytes()
        assert len(observed) == len(original) and sha(observed) == actual_sha
        if pending_ranges:
            start, end = pending_ranges[0]
            assert all(a == 0 or a == b for a, b in zip(observed[start:end], original[start:end]))
            if observed[start:end] == original[start:end]:
                pending_bytes = "original"
            elif not any(observed[start:end]):
                pending_bytes = "zeroed"
            else:
                pending_bytes = "partially-zeroed"
            expected[start:end] = observed[start:end]
        assert observed == expected, "Data changed outside authorized holes"
    else:
        assert sha(expected) == actual_sha

    output = state["published"] if stage == "afterBoot" else state["output"]
    assert all(manifest["expected"][k] == v for k, v in output.items())
    prefix = 0
    prefix_hash = sha(b"")
    if published:
        assert output == manifest["expected"] and not state.get("staged")
        prefix = len(payload)
        prefix_hash = sha(payload)
    elif stage == "afterBoot":
        assert not output
        count = committed + int(authorized)
        prefix = reference[count - 1]["output"] if count else 0
        prefix_hash = reference[count - 1]["prefixSha256"] if count else sha(b"")
        assert checkpoint["streamOutputBytes"] == prefix
        assert checkpoint["streamChunks"] == committed and checkpoint["streamPending"] == authorized
        if stage_copy:
            info, = state["staged"].values()
            data = stage_copy.read_bytes()
            assert len(data) == info["length"] and sha(data) == info["sha256"]
            assert len(data) >= prefix and sha(data[:prefix]) == prefix_hash
        else:
            assert not state["staged"] and prefix == 0

    initial = report["before"]["initialStorage"]
    released = initial["allocated"] - allocated
    ready = report["before"].get("beforeReleaseStorage")
    latest_release = ready["allocated"] - allocated if ready else None
    if stage == "final":
        assert done and committed == len(ranges) and not authorized and not torn and released > 0
    else:
        point = report["boundary"]
        if point == "StreamChunkRecorded":
            assert committed == report["occurrence"] and not authorized and released > 0
        elif point == "HoleRecorded":
            assert committed == len(ranges) and not authorized and released > 0
        elif point in ("StreamChunkReady", "StreamSparseMarked", "StreamHoleZeroed", "StreamHoleSynced"):
            assert authorized and not published
            if point in ("StreamChunkReady", "StreamSparseMarked"):
                assert pending_bytes == "original"
            if point == "StreamHoleSynced":
                assert pending_bytes == "zeroed" and released > 0
        elif point == "Published":
            assert published and authorized and pending_bytes == "original"
        elif point == "HoleZeroed":
            assert published and authorized
        elif point == "JournalBeforeWrite":
            assert not authorized and committed == 0
        elif point == "JournalAfterSync":
            assert authorized and committed == 0
    result = {"source_sha256": state["source"], "journal_sha256": sha(raw),
              "torn_journal_bytes": torn, "committed_ranges": committed_ranges,
              "pending_ranges": pending_ranges, "pending_bytes": pending_bytes,
              "verified_output_prefix_bytes": prefix, "verified_output_prefix_sha256": prefix_hash,
              "source_length": len(original), "allocation_released_bytes": released,
              "allocation_released_since_authorization_bytes": latest_release,
              "volume_free_delta_bytes": state["storage"]["free"] - initial["free"],
              "volume_free_delta_since_authorization_bytes": state["storage"]["free"] - ready["free"] if ready else None}
    Path(str(path) + f".{suffix}.validation.json").write_text(json.dumps(result, indent=2), encoding="utf-8")
    print(f"{suffix}: verified source, journal and {prefix} output bytes; {released} source allocation bytes released")
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("fixtures", type=Path)
    parser.add_argument("report", type=Path)
    parser.add_argument("stage", choices=("afterBoot", "final"))
    parser.add_argument("--cold-copy", type=Path)
    parser.add_argument("--stage-copy", type=Path)
    args = parser.parse_args()
    check(args.fixtures, args.report, args.stage, args.cold_copy, args.stage_copy)
