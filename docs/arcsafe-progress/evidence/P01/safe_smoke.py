"""Exercise the P01 Release CLI on a generated ZIP in an isolated directory."""

import hashlib
import json
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from time import perf_counter
import zipfile


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def run(cli, directory, *args):
    return subprocess.run(
        [cli, *args], cwd=directory, check=True, capture_output=True,
        encoding="utf-8", timeout=60,
    ).stdout.strip()


def smoke(cli, scratch):
    files = {
        "readme.txt": b"ArcSafe P01 generated fixture\n",
        "nested/data.bin": bytes(range(256)) * 128,
    }
    expected = {
        name: {"bytes": len(data), "sha256": sha256(data)}
        for name, data in files.items()
    }

    with TemporaryDirectory(prefix="p01-safe-", dir=scratch) as directory:
        root = Path(directory)
        source = root / "sample.zip"
        output = root / "out"
        with zipfile.ZipFile(source, "w") as archive:
            for name, data in files.items():
                archive.writestr(zipfile.ZipInfo(name, (2020, 1, 1, 0, 0, 0)), data)
        source_before = source.read_bytes()

        command = ["extract", "sample.zip", "-o", "out", "--journal", "safe.journal"]
        start = perf_counter()
        run(cli, root, *command)
        elapsed = perf_counter() - start

        status = run(cli, root, "status", "safe.journal").lower().splitlines()
        required_status = [
            "mode: safe", f"completed: {len(files)}/{len(files)}",
            "recorded logical bytes released: 0", "finished: true",
        ]
        if not all(line in status for line in required_status):
            raise RuntimeError("The journal did not record a complete, non-releasing Safe run")

        actual = {}
        for path in sorted(output.rglob("*")):
            if path.is_file():
                data = path.read_bytes()
                actual[path.relative_to(output).as_posix()] = {
                    "bytes": len(data), "sha256": sha256(data),
                }
        source_after = source.read_bytes()
        if source_after != source_before or actual != expected:
            raise RuntimeError("The archive or the extracted files differ from the reference")

        return {
            "cli_version": run(cli, root, "version"),
            "cli_sha256": sha256(cli.read_bytes()),
            "command": command,
            "exit_code": 0,
            "extract_elapsed_seconds": round(elapsed, 3),
            "journal": {"mode": "Safe", "completed": len(files), "released_bytes": 0, "done": True},
            "source": {
                "bytes": len(source_before),
                "sha256_before": sha256(source_before),
                "sha256_after": sha256(source_after),
            },
            "expected": expected,
            "extracted": actual,
        }


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit("Usage: python safe_smoke.py path/to/arcsafe.exe")
    cli_path = Path(sys.argv[1]).resolve(strict=True)
    project = Path(__file__).resolve().parents[4]
    print(json.dumps(smoke(cli_path, project / "target"), indent=2))
