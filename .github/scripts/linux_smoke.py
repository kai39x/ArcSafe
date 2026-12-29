"""Exercise the Linux release in a fresh work directory under xvfb-run."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import random
import resource
import shutil
import signal
import subprocess
import tempfile
import threading
import time
import zipfile


def check(condition, message):
    if not condition:
        raise RuntimeError(message)


def run(*args, refusal=None, **kwargs):
    result = subprocess.run(args, capture_output=True, encoding="utf-8", timeout=60, **kwargs)
    output = result.stdout + result.stderr
    if refusal:
        check(result.returncode > 0 and refusal in output, output)
    else:
        check(result.returncode == 0, output)
    return result.stdout


def fingerprint(data):
    return len(data), hashlib.sha256(data).hexdigest()


def verify(output, expected):
    actual = {}
    for path in output.rglob("*"):
        check(not path.is_symlink(), "Unexpected symlink")
        if not path.is_dir():
            actual[path.relative_to(output).as_posix()] = fingerprint(path.read_bytes())
    check(actual == expected, f"Output mismatch: {actual} vs {expected}")


def status(cli, journal):
    return json.loads(run(cli, "status", journal, "--verify-json"))


def limit_file_size():
    # Only the Safe child gets this per-file limit. The first member fits.
    resource.setrlimit(resource.RLIMIT_FSIZE, (524288, 524288))


def safe(cli, root, source, original, expected):
    selected = {name: fp for name, fp in expected.items() if name.startswith("نصوص/")}
    for name, files, flags in [
        ("كامل", expected, []),
        ("مختار", selected, ["--select", "نصوص/"]),
        ("استئناف", expected, None),
    ]:
        out, journal = root / name, root / (name + ".journal")
        command = [cli, "extract", source, "-o", out, "--journal", journal]
        if flags is None:
            stopped = subprocess.run(command, capture_output=True, timeout=60,
                                     preexec_fn=limit_file_size)
            check(stopped.returncode == -signal.SIGXFSZ or
                  (stopped.returncode > 0 and b"os error 27" in stopped.stderr),
                  f"Expected file size limit: {stopped.stderr!r}")
            state = status(cli, journal)
            check(not state["done"] and state["completed"] == 1, state)
            check(source.read_bytes() == original, "Safe changed the interrupted source")
            print("Safe interrupted by per-file limit", stopped.returncode, state)
            run(cli, "resume", journal)
        else:
            run(*command, *flags)
        verify(out, files)
        check(source.read_bytes() == original, "Safe changed its source")
        check(status(cli, journal)["done"], "Incomplete Safe journal")
        check("Recorded logical bytes released: 0\n" in run(cli, "status", journal),
              "Unexpected Safe release")
        print(name, len(files), "verified, source unchanged")


def interrupt(command, boundary):
    with subprocess.Popen([*command, "--yes", "--checkpoint-stdio"],
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
        watchdog = threading.Timer(60, child.kill)
        watchdog.start()
        try:
            for line in child.stdout:
                if line.strip() == f"CHECKPOINT 1 {boundary}".encode():
                    child.kill()
                    check(child.wait(timeout=10) == -signal.SIGKILL, "Worker already exited")
                    return
                child.stdin.write(b"continue\n")
                child.stdin.flush()
            raise RuntimeError(f"Missed {boundary}")
        finally:
            watchdog.cancel()
            if child.poll() is None:
                child.kill()


def allocated(path):
    return path.stat().st_blocks * 512


def max_space(cli, root, original, expected, boundary):
    folder = root / boundary
    folder.mkdir()
    source, out, journal = folder / "نسخة.zip", folder / "ناتج", folder / "job"
    with source.open("xb") as stream:
        stream.write(original)
        stream.flush()
        os.fsync(stream.fileno())
    before = allocated(source)
    flags = [source, "-o", out, "--mode", "max-space", "--journal", journal]
    command = [cli, "extract", *flags]
    link = folder / "second-link.zip"
    link.hardlink_to(source)
    run(*command, "--yes", refusal="multiple hard links")
    check(link.read_bytes() == original and source.samefile(link), "Hard-link guard failed")
    link.unlink()
    plan = run(cli, "plan", *flags)
    check("Accepted:" in plan and "truncation=true, hole punching=false" in plan, plan)
    run(*command, "--hole-punch", "--yes", refusal="Hole punching requires Windows NTFS")
    run(*command, refusal="Pass --yes")
    check(not out.exists() and not journal.exists() and source.read_bytes() == original,
          "Refused extraction modified the fixture")
    print(boundary, "refused hard link, sparse release and missing consent")
    interrupt(command, boundary)
    retained = source.read_bytes()
    middle = allocated(source)
    if boundary == "BeforeTruncate":
        check(retained == original and middle == before, "Premature release")
    else:
        check(0 < len(retained) < len(original) and original.startswith(retained)
              and middle < before, "First cut did not free allocation")
    snapshot = journal.read_bytes()
    run(cli, "resume", journal, refusal="Pass --yes")
    check(source.read_bytes() == retained and journal.read_bytes() == snapshot,
          "Refused resume modified the source or journal")
    print(boundary, "resume refused without fresh consent, retained bytes", len(retained))
    run(cli, "resume", journal, "--yes")
    verify(out, expected)
    after = allocated(source)
    check(status(cli, journal)["done"] and source.stat().st_size == 0 and after < before,
          "Incomplete Max-Space recovery")
    print(boundary, "verified, allocated bytes", before, middle, after,
          "released", before - after)


def gui(binary, root):
    env = dict(os.environ, HOME=str(root), XDG_CONFIG_HOME=str(root / "config"),
               XDG_DATA_HOME=str(root / "data"), XDG_STATE_HOME=str(root / "state"),
               LIBGL_ALWAYS_SOFTWARE="1", LC_ALL="C.UTF-8")
    env.pop("WAYLAND_DISPLAY", None)
    with subprocess.Popen([binary], env=env) as child:
        try:
            deadline = time.monotonic() + 25
            while time.monotonic() < deadline and child.poll() is None:
                window = subprocess.run(["xwininfo", "-name", "ArcSafe"], env=env,
                                        capture_output=True, timeout=5)
                if window.returncode == 0 and b"IsViewable" in window.stdout:
                    time.sleep(1)
                    check(child.poll() is None, "GUI quit after mapping its window")
                    print("ArcSafe window viewable on X11")
                    return
                time.sleep(0.2)
            raise RuntimeError(f"No visible ArcSafe window, exit={child.poll()}")
        finally:
            if child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    child.kill()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("release", type=Path)
    parser.add_argument("--require-ext4", action="store_true")
    args = parser.parse_args()
    cli = args.release.resolve() / "arcsafe"
    with tempfile.TemporaryDirectory(prefix="arcsafe-") as directory:
        root = Path(directory) / "تجربة"
        root.mkdir()
        fs = run("findmnt", "-n", "-o", "FSTYPE", "-T", root).strip()
        print(run(cli, "version").strip(), fs)
        check(fs == "ext4" or not args.require_ext4, "Expected local ext4")
        check(shutil.disk_usage(root).free > 128 * 1024**2, "Insufficient test space")
        source = root / "أرشيف.zip"
        rng = random.Random(17)
        files = {"نصوص/أول.txt": "مرحبا".encode(), "middle.bin": rng.randbytes(2**20),
                 "نصوص/آخر.bin": rng.randbytes(2**20)}
        with zipfile.ZipFile(source, "x") as archive:
            for name, data in files.items():
                method = zipfile.ZIP_DEFLATED if name == "middle.bin" else zipfile.ZIP_STORED
                archive.writestr(zipfile.ZipInfo(name), data, compress_type=method)
        original = source.read_bytes()
        expected = {name: fingerprint(data) for name, data in files.items()}
        print("ZIP", fingerprint(original), "reference", expected)
        safe(cli, root, source, original, expected)
        if fs == "ext4":
            for boundary in ("BeforeTruncate", "Truncated"):
                max_space(cli, root, original, expected, boundary)
        else:
            print("Skipping ext4 Max-Space checks on", fs)
        gui(cli.with_name("arcsafe-gui"), root)
        check(source.read_bytes() == original, "Reference ZIP changed")


if __name__ == "__main__":
    main()
