"""P14: qualify generated, non-solid RAR4/5 sets on a disposable NTFS workspace."""

import argparse
import json
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import tempfile

from adaptive import execute, hash_file, status
from hole_punch import allocation
from rar_advanced import args_for, copy_set
from verification import frames, source_hashes

POINTS = ("BeforeTruncate", "PartTruncated", "CutRecorded", "PartDeleted")
MAX = ["--mode", "max-space", "--rar-split"]


def run(*args):
    return subprocess.run(args, capture_output=True, encoding="utf8", timeout=60, check=True).stdout


def tree(folder):
    return {p.relative_to(folder).as_posix(): [p.stat().st_size, hash_file(p)]
            for p in sorted(folder.rglob("*")) if p.is_file() and not p.name.startswith(".arcsafe-lock-")}


def refuse(root, *args, reason=None):
    before = tree(root)
    result = subprocess.run(args, capture_output=True, encoding="utf8", timeout=60)
    assert result.returncode in (1, 2, 3, 4), (args, result)
    assert before == tree(root), ("mutation on refusal", args)
    message = result.stderr.strip().splitlines()[-1]
    if reason:
        assert reason in message, message
    message = message.replace("\\\\?\\", "").replace(str(root), "<case>")
    assert not re.search(r"[a-zA-Z]:[\\/]", message), message
    return {"exit": result.returncode, "message": message, "unchanged": True}


def options(root, parts, explicit):
    selected, more = args_for(parts, True) if explicit else (parts[1], [])
    return [selected, "-o", root / "out", "--journal", root / "job", *more]


def retained(parts, originals):
    sizes = []
    total = 0
    for part, original in zip(parts, originals, strict=True):
        if not part.exists():
            sizes.append(None)
            continue
        data = part.read_bytes()
        assert None not in sizes and original.read_bytes().startswith(data)
        sizes.append(len(data))
        total += allocation(part)
    assert sizes[0]
    for i, size in enumerate(sizes):
        if size != originals[i].stat().st_size:
            assert not any(sizes[i + 1:]), "Retained source is not a continuous prefix"
            break
    return dict(lengths=sizes, allocated=total, sha256=source_hashes(parts))


def finish(cli, root, parts, originals, expected, safe):
    check = status(cli, root / "job")
    assert check["done"] and check["completed"] == len(expected)
    outputs = tree(root / "out")
    assert outputs == expected, outputs
    left = retained(parts, originals)
    if safe:
        assert left["sha256"] == source_hashes(originals)
    else:
        assert left["lengths"] == [check["recordedLength"]] + [None] * (len(parts) - 1)
        assert left["lengths"][0] < originals[0].stat().st_size
    return dict(status=check, source=left, outputs=outputs, journal_sha256=hash_file(root / "job"))


def extraction(cli, root, originals, expected, safe, explicit):
    parts = copy_set(originals, root, explicit)
    args = options(root, parts, explicit) + ([] if safe else MAX)
    plan = run(cli, "plan", *args, "--details")
    assert "Accepted:" in plan and "Source filesystem: NTFS" in plan
    assert f"Archive volumes: {len(parts)}" in plan
    result = {"mode": "safe" if safe else "max-space", "explicit": explicit}
    if not safe:
        result["consent"] = refuse(root, cli, "extract", *args, reason="--yes")
        args.append("--yes")
        reserve = shutil.disk_usage(root).free + 1024**3
        if reserve <= 1024**4:
            result["low_space"] = refuse(root, cli, "extract", *args, "--keep-free", str(reserve))
            assert result["low_space"]["exit"] == 3
    run(cli, "extract", *args)
    result.update(finish(cli, root, parts, originals, expected, safe))
    return result


def invalid_set(cli, root, originals, fault):
    parts = copy_set(originals, root, True)
    if fault == "missing":
        parts.pop(2).unlink()
    elif fault == "duplicate":
        parts.append(parts[2])
    elif fault == "replaced":
        # Valid internal volume but wrong sequence number, with identical length.
        assert parts[2].stat().st_size == parts[1].stat().st_size
        shutil.copyfile(parts[1], parts[2])
    args = options(root, parts, True)
    return {"safe": refuse(root, cli, "extract", *args),
            "max-space": refuse(root, cli, "extract", *args, *MAX, "--yes")}


def recovery(cli, start, root, originals, expected, point, explicit):
    parts = copy_set(originals, root, explicit)
    args = options(root, parts, explicit) + MAX
    journal = root / "job"
    before = retained(parts, originals)
    assert before["sha256"] == source_hashes(originals)
    concurrent = {}

    def stop(channel, line):
        if channel != "stdout" or not line.startswith("CHECKPOINT ") or not line.endswith(" " + point):
            return False
        if point == "BeforeTruncate":
            # The first worker still owns the journal and all source handles.
            other = subprocess.run([cli, "resume", journal, "--yes"], capture_output=True, timeout=15)
            assert other.returncode != 0 and b"os error 33" in other.stderr, other
            concurrent["competing_resume"] = {"exit": other.returncode, "windows_error": 33}
        return True

    log, killed = execute([start, "extract", *args, "--yes", "--checkpoint-stdio"], stop)
    assert killed, log
    raw, records, torn = frames(journal)
    assert raw[:9] == b"ARCSAFE\x0e\n" and torn == 0
    stopped = retained(parts, originals)
    check = status(cli, journal)
    published = tree(root / "out")
    assert published == {"c.bin": expected["c.bin"]}, published
    if point == "BeforeTruncate":
        assert stopped == before
    elif point == "PartTruncated":
        assert stopped["lengths"] == before["lengths"][:-1] + [0]
    elif point == "CutRecorded":
        assert stopped["lengths"][-1] == 0 and None not in stopped["lengths"]
    elif point == "PartDeleted":
        assert stopped["lengths"][-1] is None and stopped["lengths"].count(None) == 1
    assert check["completed"] == int(point in ("CutRecorded", "PartDeleted"))
    resume = [cli, "resume", journal]
    result = dict(point=point, explicit=explicit, older=start != cli, checkpoint=check, **concurrent,
                  stopped=stopped, published=published, journal_sha256=hash_file(journal),
                  journal_version=raw[7], frames=len(records), released=before["allocated"] - stopped["allocated"],
                  no_consent=refuse(root, *resume, reason="--yes"))
    if not explicit and parts[1].suffix == ".rar":
        other = parts[1].with_name("sample.part02.rar")
        shutil.copyfile(parts[1], other)
        result["duplicate"] = refuse(root, *resume, "--yes", reason="Ambiguous archive parts")
        other.unlink()
    if not explicit and point == "BeforeTruncate":
        name = (f"sample.part{len(parts) + 1}.rar" if parts[1].suffix == ".rar"
                else f"sample.r{len(parts) - 1:02}")
        extra = parts[0].with_name(name)
        shutil.copyfile(parts[-1], extra)
        result["extra"] = refuse(root, *resume, "--yes", reason="discovered RAR volume set has changed")
        extra.unlink()
    # Restore the original file object after each test, including its NTFS identity.
    part = parts[1]
    saved = part.rename(root / "saved")
    result["missing"] = refuse(root, *resume, "--yes")
    shutil.copy2(saved, part)
    result["identical_replacement"] = refuse(root, *resume, "--yes", reason="identity changed")
    part.unlink()
    saved.rename(part)
    stamp = part.stat()
    data = part.read_bytes()
    part.write_bytes(data[:1024] + bytes([data[1024] ^ 1]) + data[1025:])
    os.utime(part, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
    result["changed_bytes"] = refuse(root, *resume, "--yes")
    part.write_bytes(data)
    os.utime(part, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
    if point == "CutRecorded":
        journal.write_bytes(raw[:-1] + bytes([raw[-1] ^ 1]))
        result["bad_journal"] = refuse(root, *resume, "--yes")
        journal.write_bytes(raw)
        final = root / "out" / "c.bin"
        original = final.read_bytes()
        final.write_bytes(original[:-1] + bytes([original[-1] ^ 1]))
        result["changed_output"] = refuse(root, *resume, "--yes")
        final.write_bytes(original)
    assert retained(parts, originals)["sha256"] == stopped["sha256"]
    run(*resume, "--yes")
    result["final"] = finish(cli, root, parts, originals, expected, False)
    return result


def lone_first(cli, root, originals, expected):
    """The final deletion can leave a .rar that discovery treats as standalone."""
    parts = copy_set(originals, root, False)
    if parts[1].suffix == ".rar":
        parts = [p.rename(p.with_name(f"Sample ({i}).rar")) for i, p in enumerate(parts, 1)]
    remaining = len(parts) - 1

    def stop(channel, line):
        nonlocal remaining
        if channel == "stdout" and line.startswith("CHECKPOINT ") and line.endswith(" PartDeleted"):
            remaining -= 1
            return remaining == 0
        return False

    log, killed = execute([cli, "extract", *options(root, parts, False), "--mode", "max-space",
                           "--yes", "--checkpoint-stdio"], stop)
    assert killed and not any(p.exists() for p in parts[1:]), log
    stopped = retained(parts, originals)
    checkpoint = status(cli, root / "job")
    assert checkpoint["completed"] == 2
    run(cli, "resume", root / "job", "--yes")
    return dict(stopped=stopped, checkpoint=checkpoint,
                final=finish(cli, root, parts, originals, expected, False))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("cli", "older", "generator", "work", "report"):
        parser.add_argument("--" + arg, type=Path, required=True)
    parser.add_argument("--seven-zip", type=Path, default=Path("C:/Program Files/7-Zip/7z.exe"))
    args = parser.parse_args()
    if not __debug__ or os.name != "nt":
        parser.error("Requires Windows with Python assertions enabled")
    cli, older, generator, seven = (p.resolve(strict=True) for p in
                                     (args.cli, args.older, args.generator, args.seven_zip))
    work = args.work.resolve(strict=True)
    assert shutil.disk_usage(work).free >= 1024**3 and not args.report.exists()
    report = dict(platform=platform.platform(), python=platform.python_version(),
                  cli=hash_file(cli), older=hash_file(older), generator=hash_file(generator),
                  seven=hash_file(seven), profiles={})
    with tempfile.TemporaryDirectory(dir=work, prefix="p14-") as tmp:
        root = Path(tmp)
        fixtures = root / "fixtures"
        run(generator, fixtures)
        expected = tree(fixtures / "input")
        assert len(expected) == 3

        def case(test, originals, *params):
            with tempfile.TemporaryDirectory(dir=root) as folder:
                return test(cli, Path(folder), originals, *params)

        for profile in sorted(fixtures.glob("rar*")):
            print(profile.name, flush=True)
            originals = sorted(profile.iterdir(), key=lambda p: (p.name != "sample.rar", p.name))
            listing = run(seven, "l", "-slt", originals[0])
            methods = re.findall(r"^Method = (.*)$", listing, re.M)[-3:]
            method = "m0" if profile.name.endswith("stored") else "m3"
            assert "Solid = -" in listing and len(methods) == 3 and all(method in m for m in methods)
            packed = int(re.search(r"^Packed Size = (\d+)$", listing.split("Path = b.bin\n")[1], re.M)[1])
            assert packed > 2 * max(p.stat().st_size for p in originals)
            reference = root / profile.name
            run(seven, "x", "-y", "-o" + str(reference), originals[0])
            assert tree(reference) == expected
            row = dict(methods=methods, b_packed_bytes=packed,
                       original=retained(originals, originals), reference=expected,
                       valid=[], rejected={}, recovery=[])
            report["profiles"][profile.name] = row
            for explicit in (False, True):
                for safe in (True, False):
                    row["valid"].append(case(extraction, originals, expected, safe, explicit))
            for fault in ("missing", "duplicate", "replaced"):
                row["rejected"][fault] = case(invalid_set, originals, fault)
            row["lone_first"] = case(lone_first, originals, expected)
            for explicit in (False, True):
                for point in POINTS:
                    print(" ", "explicit" if explicit else "discovery", point, flush=True)
                    with tempfile.TemporaryDirectory(dir=root) as folder:
                        result = recovery(cli, cli, Path(folder), originals, expected, point, explicit)
                        row["recovery"].append(result)
            with tempfile.TemporaryDirectory(dir=root) as folder:
                row["recovery"].append(recovery(cli, older, Path(folder), originals, expected,
                                                "PartDeleted", False))
            assert row["original"] == retained(originals, originals)
    assert len(report["profiles"]) == 4
    with args.report.open("x", encoding="utf8") as output:
        json.dump(report, output, indent=2)
        output.write("\n")
    print("PASS", flush=True)


if __name__ == "__main__":
    main()
