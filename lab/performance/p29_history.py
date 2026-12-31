"""Compare the archived pre-P20 CLI with the unchanged CLI in P29."""
from p29_windows import ROOT, fixture, run, sha
import json
from pathlib import Path
import shutil
import tempfile


def main():
    old = Path("lab/performance/baselines/p20/arcsafe.exe")
    assert sha(old.read_bytes()) == "9111a52f5cf4cfd22f9f5ca135aef7b63d250003636e4106e127c39978cc9d71"
    (ROOT / "p20").mkdir()
    shutil.copy(old, ROOT / "p20")
    data, expected = fixture(96)
    with (ROOT / "history.jsonl").open("x", encoding="utf-8") as sink:
        for maximum in (False, True):
            for pair in range(5):
                for version in ["p20", "after"][::1 if pair % 2 == 0 else -1]:
                    with tempfile.TemporaryDirectory(dir=ROOT, prefix="p29-") as tmp:
                        row = run(Path(tmp), version, "cli", maximum, False, False, data, expected)
                    row["pair"] = pair
                    print(json.dumps(row), file=sink, flush=True)


if __name__ == "__main__":
    main()
