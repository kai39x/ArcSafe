"""Exercise real eframe windows and CLI on independent, disposable ZIPs."""
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
from statistics import median
import subprocess
import sys
import tempfile
import time
import zipfile

ROOT = Path("target/p29").resolve()
if not __debug__:
    raise RuntimeError("Run these checks without Python optimization")


def sha(data):
    return hashlib.sha256(data).hexdigest()


def fixture(n):
    data = io.BytesIO()
    expected = {}
    with zipfile.ZipFile(data, "w") as z:
        for i in range(n):
            name = f"ملف-{i:05}.bin"
            payload = hashlib.shake_256(name.encode()).digest(4096)
            z.writestr(zipfile.ZipInfo(name), payload)
            expected[name] = (len(payload), sha(payload))
    return data.getvalue(), expected


def check(out, expected):
    actual = {p.relative_to(out).as_posix(): (p.stat().st_size, sha(p.read_bytes()))
              for p in out.rglob("*") if p.is_file()}
    assert actual == expected, (len(actual), len(expected))


def run(folder, version, route, maximum, ar, small, data, expected):
    if folder.parent != ROOT or not folder.name.startswith("p29-") or any(folder.iterdir()):
        raise ValueError("Expected a fresh temporary directory under target/p29")
    if shutil.disk_usage(ROOT).free < (2 << 30):
        raise RuntimeError("Insufficient free space for the trial")
    archive = folder / "sample.zip"
    output = folder / "sample.zip.extracted"
    review = route == "review"
    cli = route == "cli"
    exe = ROOT / version / ("arcsafe.exe" if cli else "p29-" + version + ".exe")
    row = dict(version=version, route=route, maximum=maximum, ar=ar, small=small,
               count=len(expected), source=sha(data), binary=sha(exe.read_bytes()))
    if cli:
        archive.write_bytes(data)
        args = [archive, "--output", output, "--mode", "max-space" if maximum else "safe"]
        for op in ["list", "plan"]:
            start = time.perf_counter_ns()
            subprocess.run([exe, op, *([archive] if op == "list" else args)],
                           check=True, stdout=subprocess.DEVNULL, cwd=folder)
            row[op] = (time.perf_counter_ns() - start) // 1000
        command = [exe, "extract", *args] + (["--yes"] if maximum else [])
    else:
        command = [exe]
    env = dict(os.environ, P29_AR=str(int(ar)), P29_SMALL=str(int(small)),
               P29_MAX=str(int(maximum)), P29_QUEUE=str(int(route == "queue")),
               P29_REVIEW=str(int(review)), LOCALAPPDATA=str(folder / "local"))
    start = time.perf_counter_ns()
    begin = start if cli else None
    first = None
    with subprocess.Popen(command, cwd=folder, env=env, stdin=subprocess.PIPE,
                          stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL if cli else None) as proc:
        try:
            if not cli:
                proc.stdin.write(data)
            proc.stdin.close()
            while proc.poll() is None:
                if not begin and (folder / "started").exists():
                    begin = time.perf_counter_ns()
                if begin and first is None and output.is_dir():
                    with os.scandir(output) as files:
                        if any(f.name in expected for f in files):
                            first = time.perf_counter_ns()
                if time.perf_counter_ns() - start > 90_000_000_000:
                    raise TimeoutError(route)
                time.sleep(.002)
        finally:
            if proc.poll() is None:
                proc.kill()
        assert proc.returncode == 0, (route, proc.returncode)
    row["wall"] = (time.perf_counter_ns() - start) // 1000
    if not cli:
        row.update(json.loads((folder / "result.json").read_text()))
        row["worker"] = {p.stem: int(p.read_text()) for p in folder.glob("*.us")}
    if not maximum or review:
        assert archive.read_bytes() == data
    if review:
        assert not output.exists() and not (folder / "changed").exists()
    else:
        assert begin and first
        row["first"] = (first - begin) // 1000
        check(output, expected)
    row["verified"] = True
    return row


def main():
    label, *versions = sys.argv[1:]
    assert versions and set(versions) <= {"before", "after"}
    assert label and all(c.isalnum() or c == "-" for c in label)
    with (ROOT / (label + ".jsonl")).open("x", encoding="utf-8") as sink:
        for route in (["review"] if label.startswith("draw") else ["gui", "queue", "cli"]):
            data, expected = fixture(2048 if route == "review" else 96)
            for maximum in (False, True):
                for ar, small in ([(False, False)] if route == "cli" else
                                  ([(True, True), (True, False), (False, True), (False, False)]
                                   if route == "review" else [(True, True), (False, True)])):
                    for pair in range(5 if len(versions) == 2 else 1):
                        for version in versions[::(-1 if pair % 2 else 1)]:
                            with tempfile.TemporaryDirectory(dir=ROOT, prefix="p29-") as tmp:
                                row = run(Path(tmp), version, route, maximum, ar, small, data, expected)
                            row["pair"] = pair
                            print(json.dumps(row, separators=(",", ":")), file=sink, flush=True)
                            frames = row.get("frames", [])
                            times = [f[1] for f in frames if f[0] == "redraw"][10:]
                            print(route, maximum, ar, version, pair, row["wall"],
                                  median(times) if times else row.get("first"),
                                  sum(f[2] for f in frames), flush=True)


if __name__ == "__main__":
    main()
