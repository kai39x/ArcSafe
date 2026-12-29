"""Read-only Solid 7z restart experiment. Accepts only self-generated fixtures.

The CLI runs plan and default Safe extraction. No release operation is simulated
on disk. The small inputs and reference outputs are intentionally held in RAM.
"""

import argparse
from collections import Counter
import hashlib
import json
import lzma
import multiprocessing
import os
from pathlib import Path
import platform
import random
import re
import shutil
import struct
import subprocess
import tempfile
from time import perf_counter_ns

MIB = 1 << 20
NAMES = ("a.bin", "b.bin", "c.bin")
SEED = 1313
FILTER = {"id": lzma.FILTER_LZMA2, "dict_size": MIB}


def require(ok, message):
    if not ok:
        raise ValueError(message)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def command(root, *args):
    return subprocess.run(args, cwd=root, check=True, timeout=120, capture_output=True,
                          encoding="utf-8", errors="replace").stdout


def fixture(root, seven, case):
    sizes = (6, 6, 6) if case == "boundary" else (2, 14, 2)
    rng = random.Random(SEED)
    for name, size in zip(NAMES, sizes):
        with (root / name).open("xb") as out:
            for _ in range(size * 16):
                out.write(rng.randbytes(65536) if case == "raw" else rng.randbytes(32768) * 2)
    method = ["-m0=LZMA2:d=1m:c=6m", "-mmt=2"]
    if case == "none":
        method = ["-m0=LZMA2:d=1m", "-mmt=1"]
    elif case == "filter":
        method = ["-m0=BCJ", "-m1=LZMA2:d=1m:c=6m", "-mmt=2"]
    flags = ["-t7z", *method, "-mx=1", "-ms=on", "-mhc=off", "-mtm=off", "-mta=off", "-mtc=off"]
    command(root, seven, "a", *flags, "sample.7z", *NAMES)
    return flags


def baseline(root, cli, seven, case, source):
    start = perf_counter_ns()
    plan = command(root, cli, "plan", "sample.7z", "-o", "unused", "--mode", "max-space",
                   "--stream", "--details")
    plan_ns = perf_counter_ns() - start
    counts = (3, 0) if case == "boundary" else (0, 1)
    require("Source filesystem: NTFS" in plan and "Accepted:" in plan and
            "Solid 7z streaming: %d verified restart intervals, %d whole-block fallbacks" % counts in plan,
            "Unexpected CLI plan")
    require(not (root / "unused").exists(), "Plan created output")
    listing = command(root, seven, "l", "-slt", "sample.7z")
    header, files = listing.split("----------\n")
    method = re.search(r"^Method = (.+)$", header, re.M)[1]
    require("Blocks = 1" in header.splitlines() and "Solid = +" in header.splitlines()
            and re.findall(r"^Path = (.+)$", files, re.M) == list(NAMES)
            and files.count("Encrypted = -") == 3, "Unexpected 7z layout")
    # Only fixtures with an unencoded directory and one contiguous packed stream.
    length, tail = struct.unpack_from("<QQ", source, 12)
    end = 32 + length
    require(end + tail == len(source) and source[end] == 1 and
            re.findall(r"^Packed Size = (\d+)$", files, re.M) == [str(length)]
            and re.search(rf"data 32 .* packed {length}\b", plan), "Unexpected packed extent")
    command(root, seven, "x", "-oref", "sample.7z")
    start = perf_counter_ns()
    command(root, cli, "extract", "sample.7z", "-o", "safe", "--journal", "safe.journal")
    safe_ns = perf_counter_ns() - start
    for folder in ("safe", "ref"):
        require(sorted(p.name for p in (root / folder).iterdir()) == list(NAMES), "File list differs")
    members = [(root / name).read_bytes() for name in NAMES]
    for name, expected in zip(NAMES, members):
        require((root / "safe" / name).read_bytes() == expected == (root / "ref" / name).read_bytes(),
                "Full decode differs from generated data")
    require((root / "sample.7z").read_bytes() == source, "Source changed")
    return members, method, end, dict(plan_ns=plan_ns, safe_ns=safe_ns, verified_intervals=counts[0],
                                      fallback_blocks=counts[1], safe_and_7zip_match=True)


def scan(source, end, total):
    """Parse packets by framing, never search the payload for marker bytes."""
    at, out = 32, 0
    resets, counts = [], Counter()
    while at < end:
        c = source[at]
        if c == 0:
            require(at + 1 == end and out == total, "Wrong terminator or decoded length")
            return resets, counts
        require((c in (1, 2) or c >= 0x80) and at + 3 < end, "Bad packet")
        counts[hex(c)] += 1
        if c == 1 or c >= 0xE0:
            resets.append((at, out))
        require(resets, "No initial reset")
        size = int.from_bytes(source[at + 1:at + 3], "big") + 1
        if c < 3:
            at += 3 + size
        else:
            header = 6 if c >= 0xC0 else 5
            require(at + header < end, "Truncated header")
            size += (c & 31) << 16
            at += header + int.from_bytes(source[at + 3:at + 5], "big") + 1
        out += size
        require(at < end and out <= total, "Packet exceeds block")
    raise ValueError("No terminator")


def decode(packed, size):
    decoder = lzma.LZMADecompressor(format=lzma.FORMAT_RAW, filters=[FILTER])
    result = decoder.decompress(packed, max_length=size + 1)
    require(decoder.eof and not decoder.unused_data and len(result) == size, "Wrong range")
    return result


def prove(source, end, method, reference):
    """Reject the entire index on any discrepancy, even in the final interval."""
    if method != "LZMA2:20":
        return [], "unsupported coder chain or dictionary"
    try:
        points, _ = scan(source, end, len(reference))
        if len(points) < 2:
            return [], "no internal dictionary reset"
        for (at, out), (stop, limit) in zip(points, points[1:] + [(end, len(reference))]):
            packed = source[at:stop] + (b"\0" if stop < end else b"")
            require(decode(packed, limit - out) == reference[out:limit], "Independent bytes differ")
        return points, "verified"
    except (ValueError, lzma.LZMAError) as error:
        return [], str(error)


def save(path, data):
    with path.open("xb") as stream:
        stream.write(data)
        stream.flush()
        os.fsync(stream.fileno())
    require(path.read_bytes() == data, "Checkpoint readback failed")


def stage_worker(root, archive, state, ready):
    # Decode only up to this packet. No inherited decoder or output from the oracle.
    with archive.open("rb") as stream:
        stream.seek(32)
        before = stream.read(state["offset"] - 32)
    prefix = decode(before + b"\0", state["decoded"])
    first = state["decoded"] - state["prefix_size"]
    require(sha(prefix[:first]) == state["completed_sha256"], "Unverified completed output")
    save(root / "completed", prefix[:first])
    partial = prefix[first:]
    require(sha(partial) == state["prefix_sha256"], "Unverified staged prefix")
    save(root / "stage", partial)
    save(root / "checkpoint.json", json.dumps(state, sort_keys=True).encode())
    ready.send(state["member"])
    ready.recv()  # Parent stops this disposable process at the saved checkpoint.


def remaining(parts, state):
    """Only read the packed suffix, even if a packet header straddles two parts."""
    require([p.stat().st_size for p in parts] == state["lengths"], "Part lengths changed")
    base, data, reads = 0, bytearray(), []
    for i, (part, length) in enumerate(zip(parts, state["lengths"])):
        start = max(0, state["offset"] - base)
        stop = min(length, state["end"] - base)
        if start < stop:
            with part.open("rb") as stream:
                stream.seek(start)
                data.extend(stream.read(stop - start))
            reads.append([i + 1, start, stop])
        base += length
    require(len(data) == state["end"] - state["offset"] and sha(data) == state["input_sha256"],
            "Packed suffix changed")
    return data, reads


def resume(root, parts, expected):
    # The harness keeps a trusted copy of the proven index, independent of the staged files.
    state = json.loads((root / "checkpoint.json").read_bytes())
    require(state == expected, "Checkpoint changed")
    complete = (root / "completed").read_bytes()
    prefix = (root / "stage").read_bytes()
    require(sha(complete) == state["completed_sha256"], "Completed output changed")
    require(len(prefix) == state["prefix_size"] and sha(prefix) == state["prefix_sha256"],
            "Staged prefix changed")
    packed, reads = remaining(parts, state)
    suffix = decode(packed, state["total"] - state["decoded"])
    require(sha(suffix) == state["output_sha256"], "Resumed bytes differ")
    return complete + prefix + suffix, reads


def refusal(root, parts, state, reason):
    try:
        resume(root, parts, state)
    except (ValueError, FileNotFoundError) as error:
        missing = isinstance(error, FileNotFoundError) and reason == "Missing volume"
        require(missing or str(error) == reason, "Unexpected rejection")
        return reason
    raise AssertionError("Accepted " + reason)


def checkpoint(root, source, end, members, point, split):
    at, decoded = point
    reference = b"".join(members)
    n, first = 0, 0
    while first + len(members[n]) <= decoded:
        first += len(members[n])
        n += 1
    archive = root / "sample.7z"
    parts = [archive]
    with tempfile.TemporaryDirectory(dir=root) as temp:
        job = Path(temp)
        if split:
            # Force the input header itself to cross from .001 to .002.
            parts = [job / "set.7z.001", job / "set.7z.002"]
            save(parts[0], source[:at + 2])
            save(parts[1], source[at + 2:])
        state = dict(version="lab-p13-1", method="LZMA2", dictionary=MIB, block=0,
                     offset=at, end=end, decoded=decoded, total=len(reference),
                     control=hex(source[at]), member=n, prefix_size=decoded - first,
                     prefix_sha256=sha(reference[first:decoded]), completed_sha256=sha(reference[:first]),
                     lengths=[p.stat().st_size for p in parts], input_sha256=sha(source[at:end]),
                     output_sha256=sha(reference[decoded:]))
        ctx = multiprocessing.get_context("spawn")
        parent, child = ctx.Pipe()
        worker = ctx.Process(target=stage_worker, args=(job, parts[0], state, child))
        worker.start()
        child.close()
        try:
            require(parent.poll(30) and parent.recv() == n, "No checkpoint")
        finally:
            worker.kill()
            worker.join(15)
            parent.close()
        require(worker.exitcode not in (None, 0), "Worker did not stop")
        negative = {}
        if split:
            stage = job / "stage"
            original = stage.read_bytes()
            for label, damaged in (("bit_flip", bytes([original[0] ^ 1]) + original[1:]),
                                   ("short", original[:-1]), ("extra_tail", original + b"x")):
                stage.write_bytes(damaged)
                negative[label] = refusal(job, parts, state, "Staged prefix changed")
            stage.write_bytes(original)
            negative["absent"] = refusal(job, [parts[0], job / "missing"], state, "Missing volume")
            altered = job / "changed"
            second = parts[1].read_bytes()
            save(altered, bytes([second[0] ^ 1]) + second[1:])
            negative["replacement"] = refusal(job, [parts[0], altered], state, "Packed suffix changed")
            record = job / "checkpoint.json"
            good = record.read_bytes()
            record.write_bytes(json.dumps(dict(state, offset=at + 1)).encode())
            negative["offset"] = refusal(job, parts, state, "Checkpoint changed")
            record.write_bytes(good)
        start = perf_counter_ns()
        result, reads = resume(job, parts, state)
        elapsed = perf_counter_ns() - start
        require(result == reference, "Reassembled files differ")
        require(b"".join(p.read_bytes() for p in parts) == source, "Archive parts changed")
        return dict(state=state, reads=reads, worker_stopped=True, rejected=negative,
                    resume_ns=elapsed, result_sha256=sha(result), matched=True)


def space_model(points, end, total):
    # Payload only. One volume, 1 MiB inward alignment and 64 KiB loss per
    # credited hole as in core::plan::sparse_credit on a 4 KiB allocation unit.
    peak, credit = 0, 0
    for (at, _), (stop, out) in zip(points, points[1:] + [(end, total)]):
        peak = max(peak, out - credit)
        aligned = (stop // MIB - (at + MIB - 1) // MIB) * MIB
        credit += max(0, aligned - 65536)
    return peak


def exercise(root, cli, seven, case):
    flags = fixture(root, seven, case)
    archive = root / "sample.7z"
    source = archive.read_bytes()
    members, method, end, current = baseline(root, cli, seven, case, source)
    ref = b"".join(members)
    start = perf_counter_ns()
    candidates, controls = scan(source, end, len(ref))
    scan_ns = perf_counter_ns() - start
    require([out for _, out in candidates] == ([0] if case == "none" else [0, 6 * MIB, 12 * MIB]),
            "Fixture reset locations changed")
    full_ns = None
    if method == "LZMA2:20":
        start = perf_counter_ns()
        require(decode(source[32:end], len(ref)) == ref, "Full raw block differs")
        full_ns = perf_counter_ns() - start
    start = perf_counter_ns()
    points, decision = prove(source, end, method, ref)
    proof_ns = perf_counter_ns() - start
    require(len(points) == (0 if case in ("none", "filter") else 3), "Unexpected proof result")
    negatives = {}
    if case == "raw":
        # Valid framing and a successful decode must still fail the byte comparison.
        changed = bytearray(source)
        changed[end - 2] ^= 1
        rejected, reason = prove(changed, end, method, ref)
        require(not rejected and reason == "Independent bytes differ", "Failed to detect raw corruption")
        negatives["wrong_output"] = reason
    if case == "filter":
        require("BCJ" in method, "No BCJ filter")
        # Diagnostic only. The candidate selector itself rejects this chain before decoding.
        at, out = candidates[1]
        require(decode(source[at:end], len(ref) - out) != ref[out:], "Ineffective filter fixture")
        negatives["ignoring_bcj"] = "suffix bytes differ"
    if case == "inside":
        for label, damaged in (
            ("truncated", source[:end - 1]),
            ("bad_control", source[:32] + b"\x7f" + source[33:end]),
            ("bad_payload", source[:end - 16] + bytes([source[end - 16] ^ 1]) + source[end - 15:end]),
        ):
            rejected, reason = prove(damaged, len(damaged), method, ref)
            require(not rejected, "Damaged range accepted")
            negatives[label] = reason
        # Even a valid packet boundary is insufficient without a dictionary reset.
        dependent = 32 + 6 + int.from_bytes(source[35:37], "big") + 1
        require(0x80 <= source[dependent] < 0xE0, "Expected dependent packet")
        try:
            decode(source[dependent:end], len(ref))
        except lzma.LZMAError:
            negatives["dependent_packet"] = "fresh decoder rejected"
        else:
            raise AssertionError("Dependent packet unexpectedly decoded")
    runs = [checkpoint(root, source, end, members, point, False) for point in points[1:]]
    if case == "inside":
        runs.append(checkpoint(root, source, end, members, points[1], True))
    require(archive.read_bytes() == source, "Source changed during experiment")
    whole = [(32, 0)]
    return dict(case=case, flags=flags, source_sha256=sha(source), source_unchanged=True,
                method=method, packed_end=end, current=current, member_sizes=list(map(len, members)),
                members_sha256=dict(zip(NAMES, map(sha, members))), reference_sha256=sha(ref),
                packet_counts=controls, candidates=candidates, scan_ns=scan_ns, proof_ns=proof_ns,
                full_raw_decode_ns=full_ns,
                decision=decision, negative_checks=negatives, resumes=runs,
                current_payload_model=space_model(points if case == "boundary" else whole, end, len(ref)),
                trial_payload_model=space_model(points or whole, end, len(ref)))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("--seven-zip", type=Path, default=Path(r"C:\Program Files\7-Zip\7z.exe"))
    parser.add_argument("--work", type=Path, default=Path("target"))
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    cli, seven = args.cli.resolve(strict=True), args.seven_zip.resolve(strict=True)
    root = args.work.resolve(strict=True)
    require(not args.report.exists(), "Use a new report path")
    free = shutil.disk_usage(root).free
    require(free >= 1024 * MIB, "Insufficient test space")
    report = dict(platform=platform.platform(), python=platform.python_version(), free_bytes=free,
                  cli=command(root, cli, "--version").strip(), cli_sha256=sha(cli.read_bytes()),
                  seven=command(root, seven, "i").splitlines()[1], seven_sha256=sha(seven.read_bytes()),
                  seed=SEED, cases=[])
    for case in ("boundary", "inside", "none", "filter", "raw"):
        with tempfile.TemporaryDirectory(dir=root, prefix="p13-") as temp:
            result = exercise(Path(temp), cli, seven, case)
            report["cases"].append(result)
            print(case, result["decision"], len(result["resumes"]), "resumes", flush=True)
    with args.report.open("x", encoding="utf-8") as out:
        json.dump(report, out, indent=2)
        out.write("\n")


if __name__ == "__main__":
    main()
