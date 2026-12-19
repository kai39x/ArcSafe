"""Stage 27: real WinRAR fixtures, NTFS allocation, process-kill and journal evidence."""
import argparse
import ctypes
import json
from pathlib import Path
import random
import shutil
import subprocess
import tempfile
import zipfile

from adaptive import execute, hash_file, status
from hole_punch import allocation, run
from verification import frames, output_hashes, source_hashes

MIB = 1024 * 1024
SPLIT_POINTS = ("StageWriting", "JournalMidWrite", "Published", "BeforeTruncate",
                "PartTruncated", "PartSynced", "CutSynced", "CutRecorded", "PartDeleted")
SPARSE_POINTS = ("Published", "BeforeHole", "HoleZeroed", "HoleSynced", "HoleRecorded")
STREAM_POINTS = ("StreamChunkReady", "StreamHoleZeroed", "StreamChunkRecorded")


def make_rar(rar, dest, inputs, method, split=False, solid=False):
    dest.mkdir()
    command = [rar, "a", "-ma5", "-" + method, "-s" if solid else "-s-", "-ep1", "-idq"]
    if split:
        command.append("-v1m")
    subprocess.run([*command, dest / "sample.rar", *sorted(p.name for p in inputs.iterdir())],
                   cwd=inputs, check=True)
    return sorted(dest.glob("*.rar"))


def copy_set(reference, root, distributed):
    parts = []
    for index, source in enumerate(reference):
        parent = root / ("other folder" if distributed and index % 2 else "archive")
        parent.mkdir(exist_ok=True)
        parts.append(Path(shutil.copyfile(source, parent / source.name)))
    return parts


def args_for(parts, split):
    selected = parts[1] if split else parts[0]
    extra = []
    if split:
        for part in parts:
            if part != selected:
                extra += ["--rar-part", part]
    return selected, extra


def fault_case(cli, root, evidence, reference, expected, profile, point, option, occurrence=1):
    split = len(reference) > 1
    parts = copy_set(reference, root, split)
    selected, extra = args_for(parts, split)
    journal, output = root / "job.journal", root / "out"
    before = source_hashes(parts)
    initial_alloc = sum(map(allocation, parts))
    initial_free = shutil.disk_usage(root).free
    flags = [*extra, *option]
    if "--adaptive" in option:
        # Keep a bounded usable headroom so the adaptive engine must release
        # an interior batch before it can finish the large Stored member.
        flags += ["--keep-free", str(initial_free - 96 * MIB)]
    plan = run(cli, "plan", selected, "-o", output, "--journal", journal, "--mode", "max-space", *flags, "--details")
    assert "Accepted:" in plan, plan
    observed = 0

    def stop(channel, line):
        nonlocal observed
        if channel == "stdout" and line.startswith("CHECKPOINT ") and line.split()[-1] == point:
            observed += 1
            return observed == occurrence
        return False

    log, killed = execute([cli, "extract", selected, "-o", output, "--journal", journal,
                           "--mode", "max-space", *flags, "--yes", "--checkpoint-stdio"], stop)
    assert killed, "\n".join(log)
    raw, records, torn = frames(journal)
    assert raw[:9] == b"ARCSAFE\x0e\n"
    if point == "JournalMidWrite":
        assert torn > 4
    checkpoint = status(cli, journal)
    after = source_hashes(parts)
    if split:
        missing = False
        for original, current in zip(reference, parts):
            if not current.exists():
                missing = True
                continue
            assert not missing
            with original.open("rb") as stream:
                assert stream.read(current.stat().st_size) == current.read_bytes()
    published = output_hashes(output, expected)
    actual_alloc = sum(allocation(p) for p in parts if p.exists())
    actual_free = shutil.disk_usage(root).free
    name = f"{profile}-{point}-{occurrence}"
    (evidence / f"{name}.cold.journal").write_bytes(raw)
    item = dict(profile=profile, point=point, occurrence=occurrence, result="PASS",
                source_before=before, source_at_stop=after, outputs_at_stop=published,
                source_allocation_before=initial_alloc, source_allocation_at_stop=actual_alloc,
                source_allocation_released_at_stop=initial_alloc - actual_alloc,
                volume_free_delta=actual_free-initial_free,
                journal_at_stop_sha256=hash_file(journal), records=[rec for _,_,rec in records],
                torn_tail_bytes=torn, checkpoint=checkpoint, plan=plan, log=log)
    if split and point == "CutRecorded":
        assert initial_alloc > actual_alloc
        restored = root / "restore.zip"
        run(cli, "restore", journal, "-o", restored)
        with zipfile.ZipFile(restored) as z:
            assert z.testzip() is None
            assert set(z.namelist()) == set(expected)-set(published)
        item["restore_sha256"] = hash_file(restored)
    if point in ("HoleRecorded", "StreamChunkRecorded", "PartDeleted"):
        assert initial_alloc > actual_alloc
    # A complete bad record must refuse without further source changes.
    if point in ("CutRecorded", "HoleRecorded"):
        journal.write_bytes(raw[:-1] + bytes([raw[-1] ^ 1]))
        bad = subprocess.run([cli, "resume", journal, "--yes"], capture_output=True, text=True)
        assert bad.returncode != 0 and source_hashes(parts) == after
        item["bad_journal_refusal"] = bad.stderr
        journal.write_bytes(raw)
    run(cli, "resume", journal, "--yes")
    assert status(cli, journal)["done"]
    assert output_hashes(output, expected) == expected
    item.update(final_checkpoint=status(cli, journal), final_output_sha256=expected,
                final_source=source_hashes(parts), final_journal_sha256=hash_file(journal),
                final_allocated_release=initial_alloc-sum(allocation(p) for p in parts if p.exists()))
    if split:
        assert parts[0].exists() and all(not p.exists() for p in parts[1:])
    shutil.copyfile(journal, evidence / f"{name}.final.journal")
    (evidence / f"{name}.json").write_text(json.dumps(item, indent=2), encoding="utf-8")
    print(name, "PASS", item["source_allocation_released_at_stop"], flush=True)
    return {k:item[k] for k in ("profile", "point", "occurrence", "result", "source_allocation_released_at_stop", "final_allocated_release")}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("evidence", type=Path)
    parser.add_argument("--rar", type=Path, default=Path(r"C:\Program Files\WinRAR\rar.exe"))
    args = parser.parse_args()
    cli, evidence, rar = args.cli.resolve(), args.evidence.resolve(), args.rar.resolve()
    evidence.mkdir(parents=True, exist_ok=False)
    rows = []
    with tempfile.TemporaryDirectory(prefix="arcsafe-stage27-") as temp:
        root = Path(temp)
        filesystem = ctypes.create_unicode_buffer(64)
        assert ctypes.windll.kernel32.GetVolumeInformationW(str(root.anchor), None, 0, None, None, None, filesystem, len(filesystem))
        assert filesystem.value == "NTFS"
        inputs = root / "inputs"
        inputs.mkdir()
        rng = random.Random(27)
        for name, length in [("a.bin", 800_000), ("b.bin", 3_500_000), ("c.bin", 1_300_000)]:
            (inputs / name).write_bytes(rng.randbytes(length))
        expected = {p.name: hash_file(p) for p in inputs.iterdir()}
        for profile, method in [("split-stored", "m0"), ("split-compressed", "m3")]:
            reference = make_rar(rar, root / profile, inputs, method, split=True)
            assert len(reference) > 3
            with tempfile.TemporaryDirectory(dir=root) as case:
                case = Path(case)
                parts = copy_set(reference, case, True)
                selected, extra = args_for(parts, True)
                before = source_hashes(parts)
                # Missing directory-spanning part and opt-in gate are refused.
                missing = subprocess.run([cli, "plan", selected, "-o", case / "out", *extra[:-2]], capture_output=True)
                assert missing.returncode != 0 or b"Refused:" in missing.stdout
                refused = run(cli, "plan", selected, "-o", case / "out", "--mode", "max-space", *extra)
                assert "Refused:" in refused and source_hashes(parts) == before
                listing = json.loads(run(cli, "list", selected, "--json", *extra))
                assert {entry["path"] for entry in listing["entries"]} == set(expected)
                assert "Healthy" in run(cli, "verify", selected, *extra)
                run(cli, "extract", selected, "-o", case / "out", *extra)
                assert source_hashes(parts) == before and output_hashes(case / "out", expected) == expected
                damaged = parts[2]
                original = damaged.read_bytes()
                altered = bytearray(original)
                altered[len(altered) // 2] ^= 1
                damaged.write_bytes(altered)
                damaged_hashes = source_hashes(parts)
                failed = subprocess.run([cli, "extract", selected, "-o", case / "damaged-out", "--mode", "max-space", "--rar-split", *extra, "--yes"], capture_output=True, text=True)
                assert failed.returncode != 0 and source_hashes(parts) == damaged_hashes
                assert not (case / "damaged-out.arcsafe-journal").exists()
                (evidence / f"{profile}-safe.json").write_text(json.dumps({"source_sha256": before, "output_sha256": expected, "missing_part_refused": True, "without_opt_in_refused": True, "corrupt_source_sha256": damaged_hashes, "corrupt_source_refusal": failed.stderr}, indent=2))
            for point in SPLIT_POINTS:
                with tempfile.TemporaryDirectory(dir=root) as case:
                    rows.append(fault_case(cli, Path(case), evidence, reference, expected, profile, point, ["--rar-split"]))
            with tempfile.TemporaryDirectory(dir=root) as case:
                rows.append(fault_case(cli, Path(case), evidence, reference, expected, profile, "CutRecorded", ["--rar-split"], 2))
        for split in (False, True):
            name = "solid-split" if split else "solid"
            solid = make_rar(rar, root / name, inputs, "m3", split=split, solid=True)
            with tempfile.TemporaryDirectory(dir=root) as case:
                case = Path(case)
                parts = copy_set(solid, case, split)
                selected, extra = args_for(parts, split)
                before = source_hashes(parts)
                flags = ["--rar-split"] if split else []
                refused = run(cli, "plan", selected, "-o", case / "out", "--mode", "max-space", *flags, *extra)
                assert "Refused:" in refused
                run(cli, "extract", selected, "-o", case / "out", *extra)
                assert source_hashes(parts) == before and output_hashes(case / "out", expected) == expected
                (evidence / f"{name}-safe.json").write_text(json.dumps({"source_sha256": before, "output_sha256": expected, "max_space": refused}, indent=2))
        sparse_inputs = root / "sparse-inputs"
        sparse_inputs.mkdir()
        for name, size in [("first.bin", 9), ("second.bin", 10)]:
            (sparse_inputs / name).write_bytes(bytes([size]) * size * MIB)
        expected = {p.name: hash_file(p) for p in sparse_inputs.iterdir()}
        reference = make_rar(rar, root / "sparse", sparse_inputs, "m0")
        for point in SPARSE_POINTS:
            with tempfile.TemporaryDirectory(dir=root) as case:
                rows.append(fault_case(cli, Path(case), evidence, reference, expected, "stored-hole", point, ["--hole-punch"]))
        stream_inputs = root / "stream-inputs"
        stream_inputs.mkdir()
        (stream_inputs / "large.bin").write_bytes(b"X" * 130 * MIB)
        expected = {p.name: hash_file(p) for p in stream_inputs.iterdir()}
        reference = make_rar(rar, root / "stream", stream_inputs, "m0")
        for point in STREAM_POINTS:
            with tempfile.TemporaryDirectory(dir=root) as case:
                rows.append(fault_case(cli, Path(case), evidence, reference, expected, "stored-stream", point, ["--stream=64"]))
        with tempfile.TemporaryDirectory(dir=root) as case:
            rows.append(fault_case(cli, Path(case), evidence, reference, expected, "stored-adaptive", "StreamChunkRecorded", ["--adaptive"]))
    (evidence / "summary.json").write_text(json.dumps({"filesystem": filesystem.value, "cli_sha256": hash_file(cli), "cases": rows}, indent=2))
    (evidence / "SHA256SUMS.txt").write_text("".join(f"{hash_file(p)}  {p.name}\n" for p in sorted(evidence.iterdir()) if p.is_file()))
    print(len(rows), "fault cases passed")


if __name__ == "__main__":
    main()
