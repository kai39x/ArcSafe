"""Compare predicted minimum working space with measured NTFS usage."""

import argparse
import json
from pathlib import Path
import tempfile
import zipfile

from adaptive import hash_file
from hole_punch import digest
from verification import MIB, make_reference, start_case


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    cli = args.cli.resolve(strict=True)
    cases = []
    with tempfile.TemporaryDirectory(prefix="arcsafe-space-reference-") as folder:
        parts, expected, flags = make_reference(Path(folder), 26)
        with tempfile.TemporaryDirectory(prefix="arcsafe-space-case-") as case:
            result = start_case(cli, Path(case), parts, expected, flags, headroom=48 * MIB)
            result["scenario"] = "adaptive sparse constrained headroom"
            result["estimated_working_space"] = result["estimated_peak"] - result["keep_free"]
            assert result["estimated_working_space"] <= 48 * MIB
            assert result["observed_peak_file_allocation_delta"] <= result["estimated_working_space"]
            cases.append(result)
            args.report.write_text(json.dumps({"cli_sha256": hash_file(cli), "cases": cases}, indent=2) + "\n")
            print("sparse minimum-space estimate verified against actual allocation", flush=True)
    with tempfile.TemporaryDirectory(prefix="arcsafe-space-reference-") as folder:
        root = Path(folder)
        archive = root / "generated.zip"
        entries = {"first.bin": b"A" * (20 * MIB), "second.bin": b"B" * (20 * MIB)}
        with zipfile.ZipFile(archive, "w", zipfile.ZIP_STORED) as bundle:
            for name, payload in entries.items():
                bundle.writestr(name, payload)
        original = archive.read_bytes()
        parts = []
        for index, start in enumerate(range(0, len(original), 7 * MIB + 123), 1):
            part = root / f"generated.zip.{index:03}"
            part.write_bytes(original[start:start + 7 * MIB + 123])
            parts.append(part)
        expected = {name: digest(data) for name, data in entries.items()}
        with tempfile.TemporaryDirectory(prefix="arcsafe-space-case-") as case:
            result = start_case(cli, Path(case), parts, expected, ["--adaptive"])
            result["scenario"] = "numbered split ZIP truncation"
            result["estimated_working_space"] = result["estimated_peak"]
            assert "Adaptive strategy: Truncation" in result["preflight"]
            assert result["observed_peak_file_allocation_delta"] <= result["estimated_working_space"]
            cases.append(result)
            print("split truncation estimate verified against actual allocation", flush=True)
    args.report.write_text(json.dumps({"cli_sha256": hash_file(cli), "cases": cases}, indent=2) + "\n")


if __name__ == "__main__":
    main()
