"""Validate P29 run order, terminal events and matched inputs. Times are microseconds."""
from collections import defaultdict
import json
from pathlib import Path
from statistics import median
import sys

from p29_windows import fixture, sha


def audit(root):
    sources = {n: sha(fixture(n)[0]) for n in [96, 2048]}
    groups = defaultdict(list)
    binaries = {}
    for name, expected in [("draw-final", 80), ("extract-final", 100)]:
        rows = [json.loads(s) for s in (root / (name + ".jsonl")).read_text().splitlines()]
        assert len(rows) == expected
        for r in rows:
            view = r["route"]
            review = view == "review"
            assert review == (name == "draw-final")
            maximum, ar = r["maximum"], r["ar"]
            assert r["verified"] and r["count"] == (2048 if review else 96)
            assert r["source"] == sources[r["count"]]
            key = "cli" if view == "cli" else r["version"]
            assert binaries.setdefault(key, r["binary"]) == r["binary"]
            metrics = {"wall": r["wall"]}
            if not review:
                assert 0 < r["first"] <= r["wall"]
                metrics["first"] = r["first"]
            if view == "cli":
                metrics.update(list=r["list"], plan=r["plan"])
            else:
                assert r["size"] == ([560, 500] if r["small"] else [1180, 790])
                assert r["approvals"] == int(maximum and not review)
                stages = dict(r["times"])
                metrics.update(stages)
                frames = r["frames"]
                assert frames[-1][0] == "done"
                if review:
                    draw = [f for f in frames if f[0] == "redraw"][10:]
                    assert len(draw) == 61 and r["chart_points"] > 0 and "destination" in stages
                    metrics.update(chart_points=r["chart_points"], frame=median(f[1] for f in draw),
                                   gap=median(f[3] for f in draw))
                else:
                    batches = [f for f in frames if f[2]]
                    messages = sum(f[2] for f in batches)
                    metrics.update(frame=median(f[1] for f in batches), messages=messages,
                                   batch_max=max(f[2] for f in batches),
                                   request=sum(v for k, v in stages.items() if k != "warm"))
                    if view == "gui":
                        assert messages >= 3 * r["count"] and r["files"] == [96, 96]
                    else:
                        assert view == "queue" and messages == 96
                        assert set(r["worker"]) == ({"review", "recheck"} if maximum else {"plan"})
                        metrics.update({"worker_" + k: v for k, v in r["worker"].items()})
            group = "/".join([view, "max" if maximum else "safe", "ar" if ar else "en",
                              "small" if r["small"] else "normal"])
            groups[group].append((r["pair"], r["version"], metrics))
    assert len(groups) == 18 and binaries["before"] != binaries["after"]
    result = {}
    for key, rows in sorted(groups.items()):
        assert [(p, v) for p, v, _ in rows] == [
            (p, v) for p in range(5) for v in ["before", "after"][::1 if p % 2 == 0 else -1]]
        summary = {}
        for metric in rows[0][2]:
            a, b = [[m[metric] for _, label, m in rows if label == version]
                    for version in ["before", "after"]]
            summary[metric] = dict(before=[min(a), median(a), max(a)],
                                   after=[min(b), median(b), max(b)],
                                   wins=sum(y < x for x, y in zip(a, b)),
                                   reduction_pct=round(100 * (1 - median(b) / median(a)), 2))
        result[key] = summary
    return dict(binaries=binaries, sources=sources, groups=result)


if __name__ == "__main__":
    if not __debug__:
        raise ValueError("Assertions required")
    print(json.dumps(audit(Path(sys.argv[1])), indent=2, sort_keys=True))
