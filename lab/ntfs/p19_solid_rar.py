"""Read-only Solid RAR feasibility lab. Retain all generated archives unchanged."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import random
import shutil
import subprocess
import threading


def check(condition, message):
    if not condition:
        raise RuntimeError(message)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def run(root, *args):
    result = subprocess.run(args, cwd=root, capture_output=True, timeout=90)
    check(result.returncode == 0, result.stderr.decode(errors="replace"))
    return result.stdout.decode("utf-8", errors="replace")


def verify(out, expected):
    check(out.is_dir(), "Missing output directory")
    entries = list(out.iterdir())
    check(all(f.is_file() and not f.is_symlink() for f in entries), "Unexpected output")
    actual = {f.name: f.read_bytes() for f in entries}
    check(actual == expected, "File set or byte mismatch")
    return {name: sha(data) for name, data in actual.items()}


def interrupt(root, command):
    with subprocess.Popen(command, cwd=root, stderr=subprocess.PIPE) as child:
        watchdog = threading.Timer(60, child.kill)
        watchdog.start()
        try:
            for line in child.stderr:
                if line.startswith(b'[2/2] "b.bin"'):
                    child.kill()
                    check(child.wait(timeout=10) != 0, "Child finished before interruption")
                    return
            raise RuntimeError("Second member was not reached")
        finally:
            watchdog.cancel()
            if child.poll() is None:
                child.kill()


def safe(root, cli, source, expected, solid):
    original = source.read_bytes()
    label = source.stem
    inspected = run(root, cli, "inspect", source.name).splitlines()
    check("Safe: supported" in inspected, inspected)
    info = {}
    if solid:
        check("Solid: yes" in inspected, inspected)
        # Plan only, never execute or confirm a release.
        plan = run(root, cli, "plan", source.name, "-o", label + "-unused",
                   "--journal", label + "-unused.journal", "--mode", "max-space")
        refusal = [line for line in plan.splitlines() if line.startswith("Refused:")]
        check(len(refusal) == 1 and "non-solid" in refusal[0] and "Accepted:" not in plan,
              "Expected a Solid RAR refusal on Windows")
        check(not list(root.glob(label + "-unused*")) and source.read_bytes() == original,
              "Preflight changed the fixture")
        info["max_space_plan"] = refusal[0]

    for mode in (["full", "select", "resume"] if solid else ["full"]):
        out = label + "-" + mode
        journal = out + ".journal"
        files = expected
        command = [cli, "extract", source.name, "-o", out, "--journal", journal]
        if mode == "select":
            command.extend(["--select", "b.bin"])
            files = {"b.bin": expected["b.bin"]}
        if mode == "resume":
            interrupt(root, command)
            interrupted = json.loads(run(root, cli, "status", journal, "--verify-json"))
            check(not interrupted["done"] and interrupted["completed"] == 1, interrupted)
            check((root / out / "a.bin").read_bytes() == expected["a.bin"] and
                  source.read_bytes() == original, "Interrupted data mismatch")
            info["interrupted"] = interrupted
            run(root, cli, "resume", journal)
        else:
            run(root, *command)
        hashes = verify(root / out, files)
        status = run(root, cli, "status", journal).splitlines()
        state = json.loads(run(root, cli, "status", journal, "--verify-json"))
        check("Mode: safe" in status and "Recorded logical bytes released: 0" in status
              and state["done"] and state["completed"] == len(files), state)
        check(source.read_bytes() == original, "Safe changed the archive")
        info[mode] = {"outputs": hashes, "state": state, "released": 0}
    return info


def study(root, tools, expected, source):
    cli, probe, seven = tools
    original = source.read_bytes()
    solid = source.stem.endswith("-solid")
    layout = json.loads(run(root, probe, "layout", source.name))
    check(layout["solid"] == solid and layout["clone_matches"], layout)
    check(layout["fresh_matches"] == (not solid), "Unexpected fresh decoder result")
    first, second = layout["first"], layout["second"]
    start, end = first["start"], first["end"]
    check(0 < start < end < second["start"] < second["end"] <= len(original), layout)

    listing = run(root, seven, "l", "-slt", source.name).splitlines()
    flags = [line for line in listing if line.startswith("Solid = ")]
    check(flags[0] == ("Solid = " + ("+" if solid else "-")), "Unexpected 7-Zip solid flag")
    sizes = [int(line.split(" = ")[1]) for line in listing if line.startswith("Packed Size = ")]
    check(sizes == [end - start, second["end"] - second["start"]], sizes)
    reference = source.stem + "-7zip"
    run(root, seven, "x", "-o" + reference, source.name)
    hashes = verify(root / reference, expected)

    # Persist a full packed copy, not a decoder snapshot. Every probe is a new process.
    cache = root / (source.name + ".cache")
    with cache.open("xb") as copy:
        copy.write(original[start:end])
        copy.flush()
        os.fsync(copy.fileno())
    check(cache.read_bytes() == original[start:end], "Saved prefix mismatch")
    policies = ["allow", "deny", "cache"]
    if solid:
        damaged = bytearray(original[start:end])
        damaged[len(damaged) // 2] ^= 1
        with (root / (source.name + ".damaged")).open("xb") as copy:
            copy.write(damaged)
        policies.append("damaged")
    probes = {}
    for api in ("open_member", "read_members_at"):
        probes[api] = {}
        for policy in policies:
            result = json.loads(run(root, probe, "probe", source.name,
                                    str(start), str(end), policy, api))
            check(result["header_phase_prior_bytes"] == 0, result)
            check(result["decode_prior_bytes"] == (end - start if solid and policy == "allow" else 0),
                  result)
            if policy == "damaged":
                check(result["cached_bytes"] > 0 and result["denied_reads"] == 0
                      and not result["matches"] and result["error"], result)
            else:
                check(result["cached_bytes"] == (end - start if solid and policy == "cache" else 0),
                      result)
            if solid and policy == "deny":
                check(result["denied_reads"] > 0 and not result["matches"] and
                      "P19 prior payload unavailable" in (result["error"] or ""), result)
            elif policy != "damaged":
                check(result["matches"] and result["denied_reads"] == 0 and not result["error"],
                      result)
            probes[api][policy] = result
    info = safe(root, cli, source, expected, solid)
    check(source.read_bytes() == original, "Input modified")
    return {"size": len(original), "sha256_before": sha(original),
            "sha256_after": sha(source.read_bytes()), "layout": layout, "packed_bytes": sizes,
            "cache_bytes": cache.stat().st_size, "cache_sha256": sha(cache.read_bytes()),
            "seven_zip": hashes, "probes": probes, "safe": info}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, default=Path("target/release/arcsafe.exe"))
    parser.add_argument("--probe", type=Path, default=Path("target/release/examples/p19_solid_rar.exe"))
    parser.add_argument("--seven-zip", type=Path, default=Path("C:/Program Files/7-Zip/7z.exe"))
    parser.add_argument("--work", type=Path, required=True, help="New directory on local NTFS")
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    os.environ.pop("ARCSAFE_TIMINGS", None)
    tools = tuple(path.resolve(strict=True) for path in (args.cli, args.probe, args.seven_zip))
    root = args.work.resolve()
    check(not args.report.exists(), "Choose a new report name")
    root.mkdir(parents=True)
    check(shutil.disk_usage(root).free >= 256 << 20, "Insufficient free space")
    rng = random.Random(19)
    a = b"".join(rng.randbytes(4096) * 2 for _ in range(128))
    expected = {"a.bin": a, "b.bin": a[524288:] + a[:524288]}
    for name, data in expected.items():
        (root / name).write_bytes(data)
    run(root, tools[1], "generate")
    cases = {}
    for family in ("rar4", "rar5"):
        for kind in ("solid", "control"):
            name = f"{family}-{kind}.rar"
            cases[name] = study(root, tools, expected, root / name)
            print("Verified", name, cases[name]["packed_bytes"])
    report = {"arc_version": run(root, tools[0], "version").strip(), "seed": 19,
              "tools": {p.name: sha(p.read_bytes()) for p in tools},
              "expected": {name: sha(data) for name, data in expected.items()}, "cases": cases}
    with args.report.open("x", encoding="utf-8") as out:
        json.dump(report, out, indent=2, sort_keys=True)
        out.write("\n")


if __name__ == "__main__":
    main()
