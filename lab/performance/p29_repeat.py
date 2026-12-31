"""Repeat the two uncertain latency controls with reversed initial order."""
import json
from pathlib import Path
from statistics import median
import sys
import tempfile

from p29_windows import ROOT, fixture, run, sha

CASES = (("gui", False, False), ("queue", True, True))


def repeat():
    data, expected = fixture(96)
    with (ROOT / "repeat.jsonl").open("x", encoding="utf-8") as sink:
        for pair in range(5, 15):
            for route, maximum, ar in CASES:
                for version in ["before", "after"][::1 if pair % 2 == 0 else -1]:
                    with tempfile.TemporaryDirectory(dir=ROOT, prefix="p29-") as tmp:
                        row = run(Path(tmp), version, route, maximum, ar, True, data, expected)
                    row["pair"] = pair
                    print(json.dumps(row, separators=(",", ":")), file=sink, flush=True)


def audit(root):
    def load(name):
        return [json.loads(line) for line in (root / (name + ".jsonl")).read_text().splitlines()]

    summary = json.loads((root / "summary.json").read_text())
    source = sha(fixture(96)[0])
    old = "9111a52f5cf4cfd22f9f5ca135aef7b63d250003636e4106e127c39978cc9d71"
    history, extra = load("history"), load("repeat")
    assert len(history) == 20 and len(extra) == 40
    for r in history + extra:
        assert r["verified"] and r["source"] == source and r["count"] == 96
        if r["route"] == "cli":
            assert r["binary"] == (old if r["version"] == "p20" else summary["binaries"]["cli"])
        else:
            assert r["binary"] == summary["binaries"][r["version"]]
            assert r["approvals"] == int(r["maximum"]) and r["size"] == [560, 500]
            assert (r["route"], r["maximum"], r["ar"]) in CASES
            assert r["frames"][-1][0] == "done"
            if r["route"] == "queue":
                assert sum(f[2] for f in r["frames"]) == 96
            else:
                assert r["files"] == [96, 96]

    def compare(rows, names, pairs):
        assert [(r["pair"], r["version"]) for r in rows] == [
            (p, v) for p in pairs for v in names[::1 if p % 2 == 0 else -1]]
        result = {}
        for metric in ("first", "request", "frame"):
            def value(r):
                if metric == "request":
                    return sum(v for k, v in r["times"] if k != "warm") if "times" in r else r["wall"]
                if metric == "frame":
                    return median(f[1] for f in r["frames"] if f[2])
                return r[metric]

            if metric == "frame" and "frames" not in rows[0]:
                continue
            a, b = [[value(r) for r in rows if r["version"] == v] for v in names]
            result[metric] = [median(a), median(b), sum(y < x for x, y in zip(a, b))]
        return result

    for maximum in (False, True):
        print("pre-P20 vs current", maximum, compare(
            [r for r in history if r["maximum"] == maximum], ["p20", "after"], range(5)))
    for route, maximum, ar in CASES:
        for start in (5, 0):
            rows = [r for r in load("extract-final") + extra
                    if (r["route"], r["maximum"], r["ar"]) == (route, maximum, ar)
                    and r["pair"] >= start]
            print(route, start, compare(rows, ["before", "after"], range(start, 15)))


if __name__ == "__main__":
    if not __debug__:
        raise ValueError("Assertions required")
    if len(sys.argv) == 1:
        repeat()
    else:
        audit(Path(sys.argv[1]))
