"""Isolate first paint of Queue from the Max-Space job's dispatch."""
from pathlib import Path
from statistics import median
import json
import os
import shutil
import subprocess
import sys
import tempfile

from p29_windows import ROOT, fixture, run, sha


def compare():
    for v in ("before", "after"):
        project = ROOT / v
        unit = project / "crates/gui/src/trial.rs"
        code = unit.read_text(encoding="utf-8")
        marker = 'self.queue = flag("P29_QUEUE");'
        assert code.count(marker) == 1
        # Only change the first view of the instrumented app. Keep both
        # original measurement binaries and the checkout untouched.
        unit.write_text(code.replace(marker, marker + """
                if self.queue && flag("P29_OPEN_QUEUE") {
                    app.view = View::Queue;
                }"""), encoding="utf-8")
        exe = "p29-" + v
        try:
            subprocess.run(["cargo", "+stable", "build", "--locked", "--release", "--offline",
                            "--manifest-path", str(project / "Cargo.toml"),
                            "--target-dir", "target", "-p", exe], check=True)
        finally:
            unit.write_text(code, encoding="utf-8")
        (ROOT / ("view-" + v)).mkdir()
        shutil.copy(Path("target/release", exe + ".exe"),
                    ROOT / ("view-" + v) / ("p29-view-" + v + ".exe"))

    data, expected = fixture(96)
    with (ROOT / "dispatch.jsonl").open("x", encoding="utf-8") as sink:
        for pair in range(10):
            for opened in [False, True][::1 if pair % 2 == 0 else -1]:
                os.environ["P29_OPEN_QUEUE"] = str(int(opened))
                for v in ["view-after", "view-before"][::1 if pair % 2 == 0 else -1]:
                    with tempfile.TemporaryDirectory(dir=ROOT, prefix="p29-") as tmp:
                        row = run(Path(tmp), v, "queue", True, True, True, data, expected)
                    row.update(pair=pair, opened=opened)
                    print(json.dumps(row, separators=(",", ":")), file=sink, flush=True)


def audit(root):
    source = sha(fixture(96)[0])
    rows = [json.loads(s) for s in (root / "dispatch.jsonl").read_text().splitlines()]
    assert len(rows) == 40
    for r in rows:
        assert r["source"] == source and r["verified"] and r["approvals"] == 1
        assert r["ar"] and r["maximum"] and r["route"] == "queue" and r["size"] == [560, 500]
        assert sum(f[2] for f in r["frames"]) == 96 and r["frames"][-1][0] == "done"
        r.update(dict(r["times"]))
        r["request"] = r["add"] + r["dispatch"] + r["execute"]
        r["frame"] = median(f[1] for f in r["frames"] if f[2])
        r["after_review"] = r["first"] - r["dispatch"]
    for version in ("view-before", "view-after"):
        hashes = {r["binary"] for r in rows if r["version"] == version}
        assert len(hashes) == 1
        print(version, hashes.pop())
    for opened in (False, True):
        group = [r for r in rows if r["opened"] == opened]
        assert [(r["pair"], r["version"]) for r in group] == [
            (p, v) for p in range(10) for v in
            ["view-after", "view-before"][::1 if p % 2 == 0 else -1]]
        for m in ("dispatch", "first", "after_review", "request", "frame"):
            a, b = [[r[m] for r in group if r["version"] == v]
                    for v in ["view-before", "view-after"]]
            print("open" if opened else "switch", m, median(a), median(b),
                  sum(x > y for x, y in zip(a, b)))


if __name__ == "__main__":
    if len(sys.argv) == 1:
        compare()
    else:
        audit(Path(sys.argv[1]))
