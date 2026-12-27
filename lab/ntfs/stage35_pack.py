"""Exercise portable ArcSafe Pack with generated Windows fixtures and 7-Zip."""

import argparse
import hashlib
import json
from pathlib import Path
import random
import subprocess
import tempfile


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def inventory(root):
    return {
        path.relative_to(root).as_posix(): None if path.is_dir() else digest(path)
        for path in sorted(root.rglob("*"))
    }


def run(binary, *args, success=True):
    proc = subprocess.run([str(binary), *map(str, args)], capture_output=True, check=False)
    if (proc.returncode == 0) != success:
        error = proc.stderr.decode("utf-8", errors="replace")
        raise AssertionError(f"{binary.name} {args[0]} exited {proc.returncode}: {error}")
    return proc.returncode


def matrix(cli, seven_zip, scratch):
    inputs = scratch / "inputs"
    source = inputs / "ملفات"
    (source / "empty").mkdir(parents=True)
    (source / "zero.txt").touch()
    (source / "nested").mkdir()
    (source / "nested" / "日本語.bin").write_bytes(random.Random(35).randbytes(180_000))
    (source / "nested" / "compressible.txt").write_bytes(b"ArcSafe Pack\n" * 22_000)
    extra = inputs / "notes.txt"
    extra.write_text("Generated source\n", encoding="utf-8")
    before = inventory(inputs)
    password = "ArcSafeStage35Synthetic"
    password_file = scratch / "fixture-password"
    password_file.write_bytes(password.encode("ascii"))
    wrong = scratch / "wrong-password"
    wrong.write_bytes(b"different password")
    password_args = ("--password-file", password_file)

    rows = []
    for extension in ("zip", "7z"):
        for split in (False, True):
            for encrypted in (False, True):
                label = f"{extension}-{'parts' if split else 'single'}-{'aes' if encrypted else 'plain'}"
                output = scratch / f"{label}.{extension}"
                level = 9 if encrypted else (5 if split else 0)
                args = [source, extra, "-o", output, "--level", level]
                if encrypted:
                    args.extend(password_args)
                if split:
                    args.extend(("--part-size", "64KiB"))
                run(cli, "pack", *args)

                parts = sorted(output.with_name(output.name + ".parts").iterdir()) if split else [output]
                if split:
                    assert len(parts) >= 3 and not output.exists()
                    assert [p.name for p in parts] == [f"{output.name}.{i:03d}" for i in range(1, len(parts) + 1)]
                    assert all(p.stat().st_size == 65536 for p in parts[:-1])
                    assert 0 < parts[-1].stat().st_size <= 65536
                first = parts[0]
                options = password_args if encrypted else ()
                external_password = (f"-p{password}",) if encrypted else ()
                run(cli, "verify", first, *options)
                run(seven_zip, "t", *external_password, first)
                arc_output = scratch / f"{label}-arcsafe"
                independent = scratch / f"{label}-7zip"
                run(cli, "extract", first, "-o", arc_output, *options)
                run(seven_zip, "x", "-y", f"-o{independent}", *external_password, first)
                for folder in (arc_output, independent):
                    extracted = inventory(folder)
                    assert extracted == before, (label, sorted(extracted))
                assert inventory(inputs) == before

                wrong_password_exit = None
                if encrypted:
                    wrong_password_exit = run(cli, "verify", first, "--password-file", wrong, success=False)
                volumes = [
                    {"name": part.name, "bytes": part.stat().st_size, "sha256": digest(part)}
                    for part in parts
                ]
                run(cli, "pack", *args, success=False)
                assert [digest(part) for part in parts] == [part["sha256"] for part in volumes]
                rows.append({
                    "case": label, "result": "PASS", "level": level,
                    "volumes": volumes, "wrong_password_exit": wrong_password_exit,
                    "arcsafe_extract_matches": True, "seven_zip_extract_matches": True,
                    "source_unchanged": True, "existing_destination_refused": True,
                })
    return {"result": "PASS", "cli_sha256": digest(cli), "source_entries_sha256": before, "cases": rows}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("arcsafe", type=Path)
    parser.add_argument("seven_zip", type=Path)
    parser.add_argument("scratch_parent", type=Path)
    parser.add_argument("report", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="stage35-pack-", dir=args.scratch_parent) as directory:
        report = matrix(args.arcsafe.resolve(), args.seven_zip.resolve(), Path(directory).resolve())
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"{len(report['cases'])} cases passed")


if __name__ == "__main__":
    main()
