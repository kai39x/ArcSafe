"""Verify the macOS release on APFS. --portable checks only shared Safe behavior."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import random
import shutil
import subprocess
import sys
import tempfile
import threading
import zipfile


def check(condition, message):
    if not condition:
        raise RuntimeError(message)


def run(*args, refusal=None):
    result = subprocess.run(args, capture_output=True, encoding="utf-8", timeout=60)
    if refusal:
        check(result.returncode > 0 and refusal in result.stderr, result.stderr or result.stdout)
        print("Refused", result.returncode, refusal)
    else:
        check(result.returncode == 0, result.stderr)
    return result.stdout


def fingerprint(data):
    return len(data), hashlib.sha256(data).hexdigest()


def make_zip(path, files):
    with zipfile.ZipFile(path, "x") as archive:
        for name, data in files.items():
            method = zipfile.ZIP_DEFLATED if name == "middle.bin" else zipfile.ZIP_STORED
            archive.writestr(zipfile.ZipInfo(name), data, compress_type=method)
    return path.read_bytes()


def output_hashes(out):
    actual = {}
    for path in out.rglob("*"):
        check(not path.is_symlink(), "Unexpected symlink")
        if not path.is_dir():
            actual[path.relative_to(out).as_posix()] = fingerprint(path.read_bytes())
    return actual


def verify(out, expected):
    actual = output_hashes(out)
    check(actual == expected, f"Output mismatch: {actual} vs {expected}")


def check_state(cli, journal, completed, done):
    state = json.loads(run(cli, "status", journal, "--verify-json"))
    check(state["done"] is done and state["completed"] == completed, state)
    lines = run(cli, "status", journal).splitlines()
    check("Mode: safe" in lines and "Recorded logical bytes released: 0" in lines, lines)
    print(journal.name, "Safe, released 0 bytes", state)


def interrupt(command):
    # Only terminate this generated fixture's child, after the first publication.
    with subprocess.Popen(command, stderr=subprocess.PIPE) as child:
        watchdog = threading.Timer(60, child.kill)
        watchdog.start()
        try:
            for line in child.stderr:
                if line.startswith(b"[2/3] "):
                    child.kill()
                    check(child.wait(timeout=10) != 0, "Missed interruption")
                    return
            raise RuntimeError("Did not reach the second file")
        finally:
            watchdog.cancel()
            if child.poll() is None:
                child.kill()


def safe(cli, root, source, original, expected):
    for label in ("كامل", "موجود", "استئناف"):
        out, journal = root / label, root / (label + ".journal")
        command = [cli, "extract", source, "-o", out, "--journal", journal]
        files = expected.copy()
        count = len(expected)
        if label == "موجود":
            (out / "نصوص").mkdir(parents=True)
            existing = {"نصوص/أول.txt": b"keep this file", "other.txt": b"unrelated"}
            for name, data in existing.items():
                (out / name).write_bytes(data)
            saved = {name: fingerprint(data) for name, data in existing.items()}
            run(*command, refusal="Output directory already exists")
            check(not journal.exists() and source.read_bytes() == original, "Unsafe refusal")
            verify(out, saved)
            run(*command, "--skip-existing")
            files.update(saved)
            count -= 1
        elif label == "استئناف":
            interrupt(command)
            check_state(cli, journal, 1, False)
            check(source.read_bytes() == original, "Interrupted source changed")
            first = out / "نصوص/أول.txt"
            saved = first.read_bytes()
            check(fingerprint(saved) == expected["نصوص/أول.txt"], "First file changed")
            # A completed member is no longer safe to trust based on size alone.
            first.write_bytes(bytes([saved[0] ^ 1]) + saved[1:])
            interrupted = output_hashes(out)
            checkpoint = journal.read_bytes()
            run(cli, "resume", journal, refusal="Previously completed output changed")
            verify(out, interrupted)
            check(journal.read_bytes() == checkpoint and source.read_bytes() == original,
                  "Refused resume changed the journal or source")
            first.write_bytes(saved)
            run(cli, "resume", journal)
        else:
            run(*command)
        verify(out, files)
        check_state(cli, journal, count, True)
        check(source.read_bytes() == original, "Safe changed its source")
        print(label, len(files), "file hashes matched, source unchanged")


def collisions(cli, root):
    for label, names in [
        ("arabic", ("أول.txt", "ا\u0654ول.txt")),
        ("case", ("File.txt", "file.txt")),
        ("directory", ("نصوص", "نصوص/file.txt")),
    ]:
        source = root / (label + ".zip")
        out, journal = root / label, root / (label + ".journal")
        original = make_zip(source, {names[0]: b"one", names[1]: b"two"})
        print("Collision", label)
        run(cli, "extract", source, "-o", out, "--journal", journal,
            refusal="Duplicate, case collision or file/directory conflict")
        check(source.read_bytes() == original and not out.exists() and not journal.exists(),
              "Collision modified the fixture")


def macos_binaries(cli, root):
    print("macOS", platform.mac_ver()[0], "process architecture", platform.machine())
    for binary in (cli, cli.with_name("arcsafe-gui")):
        check(binary.is_file() and os.access(binary, os.X_OK), "Missing executable")
        archs = run("lipo", "-archs", binary).split()
        print(binary.name, archs, fingerprint(binary.read_bytes()))
        check(platform.machine() in archs, "Binary does not match process architecture")
    device = run("/bin/df", "-P", root).splitlines()[-1].split()[0]
    mounts = run("/sbin/mount").splitlines()
    volumes = [line for line in mounts if line.startswith(device + " on ")]
    check(any(line.endswith(" (apfs)") or " (apfs," in line for line in volumes),
          "Test volume is not APFS")
    doctor = run(cli, "doctor", root).splitlines()
    for field in ("Platform: macos", "Filesystem: apfs", "Qualified truncation: no",
                  "Qualified hole punching: no"):
        check(field in doctor, field + " expected")
        print(field)
    print("GUI binary inspected only, no graphical session required")


def refuse_release(cli, root, original):
    source, out, journal = root / "نسخة.zip", root / "رفض", root / "رفض.journal"
    source.write_bytes(original)
    flags = [source, "-o", out, "--journal", journal, "--mode", "max-space"]
    reason = "Max-Space is disabled on this platform"
    plan = run(cli, "plan", *flags)
    for field in ("Source filesystem: apfs", "Output filesystem: apfs",
                  "Qualified source release: truncation=false, hole punching=false",
                  "Refused: " + reason, "Try --mode safe"):
        check(field in plan, plan)
    check("Accepted:" not in plan, plan)
    print(*[line for line in plan.splitlines() if line.startswith(("Refused:", "Try "))])
    check(not out.exists() and not journal.exists() and source.read_bytes() == original,
          "Preflight modified the fixture")
    for options, message in [([], reason), (["--eof-only"], reason),
                             (["--hole-punch"], "Hole punching requires Windows NTFS")]:
        run(cli, "extract", *flags, *options, "--yes", refusal=message)
        check(not out.exists() and not journal.exists() and source.read_bytes() == original,
              "Refused release modified the fixture")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("release", type=Path)
    parser.add_argument("--portable", action="store_true", help="Safe checks only, no APFS result")
    args = parser.parse_args()
    if not args.portable and sys.platform != "darwin":
        parser.error("Requires macOS on APFS. Use --portable for shared Safe checks only.")
    os.environ.pop("ARCSAFE_TIMINGS", None)
    cli = args.release.resolve() / ("arcsafe.exe" if os.name == "nt" else "arcsafe")
    with tempfile.TemporaryDirectory(prefix="arcsafe-p18-") as directory:
        root = Path(directory).resolve() / "تجربة"
        root.mkdir()
        check(shutil.disk_usage(root).free >= 128 * 1024**2, "Insufficient test space")
        if args.portable:
            print("Portable Safe only", sys.platform, "APFS and macOS binaries NOT TESTED")
        else:
            macos_binaries(cli, root)
        print(run(cli, "version").strip())
        source = root / "أرشيف.zip"
        files = {"نصوص/أول.txt": "مرحبا".encode(), "middle.bin": random.Random(18).randbytes(8 << 20),
                 "نصوص/آخر.bin": bytes(range(256)) * 256}
        original = make_zip(source, files)
        expected = {name: fingerprint(data) for name, data in files.items()}
        print("ZIP", fingerprint(original), "reference", expected)
        safe(cli, root, source, original, expected)
        collisions(cli, root)
        if not args.portable:
            refuse_release(cli, root, original)
        check(source.read_bytes() == original, "Reference ZIP changed")
        print("PASS", "portable Safe only" if args.portable else "macOS APFS CLI")


if __name__ == "__main__":
    main()
