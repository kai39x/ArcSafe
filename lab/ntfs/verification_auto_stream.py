"""Verify automatic 256 MiB target and restart with a real large Deflate ZIP."""

import argparse
import json
from pathlib import Path
import tempfile

from streaming import MIB, exercise, fixture, sha


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    cli = args.cli.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="arcsafe-auto-reference-") as reference:
        archive, payload = fixture(Path(reference), "zip", 600)
        with tempfile.TemporaryDirectory(prefix="arcsafe-auto-case-") as case:
            result = exercise(cli, Path(case), archive, payload, "auto", "StreamChunkRecorded", 1)
            checkpoint = result["checkpoint"]["streamOutputBytes"]
            assert 256 * MIB <= checkpoint < 257 * MIB, checkpoint
            assert result["allocation_released"] > 0
    args.report.write_text(json.dumps({"cli_sha256": sha(cli), "file_bytes": 600 * MIB,
                                      "case": result}, indent=2) + "\n")
    print(f"automatic 256 MiB target: resumed at {checkpoint} bytes", flush=True)


if __name__ == "__main__":
    main()
