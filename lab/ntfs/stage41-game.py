"""Exercise Game mode from the portable Windows CLI on generated NTFS fixtures."""
import hashlib
import io
import json
from pathlib import Path
import random
import subprocess
import sys
import tarfile
import time
import zipfile


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def invoke(cli, *args, success=True):
    result = subprocess.run([cli, *args], text=True, capture_output=True, timeout=120)
    assert (result.returncode == 0) == success, (args, result.stdout, result.stderr)
    return result


def fixture(root):
    root.mkdir()
    archive = root / "reference.zip"
    rng = random.Random(41)
    expected = {}
    executable = bytearray(68)
    executable[:2] = b"MZ"
    executable[60] = 64
    executable[64:] = b"PE\0\0"
    with zipfile.ZipFile(archive, "x") as writer:
        for name, content in [("Game/Binaries/Game.exe", executable), ("Game/Fake.exe", b"plain")]:
            writer.writestr(name, content)
            expected[name] = hashlib.sha256(content).hexdigest()
        for name in ("Game/Data/first.pak", "Game/Data/second.pak"):
            whole = hashlib.sha256()
            with writer.open(name, "w", force_zip64=True) as stream:
                for _ in range(48):
                    block = rng.randbytes(1 << 20)
                    whole.update(block)
                    stream.write(block)
            expected[name] = whole.hexdigest()
    size = archive.stat().st_size
    parts = []
    with archive.open("rb") as stream:
        while block := stream.read(24 << 20):
            path = root / f"game.zip.{len(parts) + 1:03}"
            path.write_bytes(block)
            parts.append(path)
    return parts, expected, size


def interrupted(cli, args):
    with subprocess.Popen([cli, "extract", *args, "--yes", "--checkpoint-stdio"],
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          text=True) as worker:
        try:
            for line in worker.stdout:
                if line.strip() == "CHECKPOINT 1 CutRecorded":
                    return
                if line.startswith("CHECKPOINT "):
                    worker.stdin.write("continue\n")
                    worker.stdin.flush()
            raise RuntimeError(worker.stderr.read())
        finally:
            if worker.poll() is None:
                worker.kill()
            worker.wait(timeout=15)


def main(cli, root, report_dir):
    parts, expected, original = fixture(root / "CLI")
    output = root / "CLI" / "out"
    journal = output.with_suffix(".arcsafe-journal")
    args = (parts[0], "-o", output, "--mode", "game")
    original_hashes = [digest(path) for path in parts]
    for path in (parts[1], parts[-1]):
        hidden = path.with_suffix(".hidden")
        path.rename(hidden)
        try:
            invoke(cli, "extract", *args, "--yes", success=False)
            assert not output.exists() and not journal.exists()
        finally:
            hidden.rename(path)
    plan = invoke(cli, "plan", parts[2], "-o", output, "--mode", "game").stdout
    assert "Game recommendation: max-space" in plan, plan
    refuse = invoke(cli, "extract", *args, success=False)
    assert "Pass --yes" in refuse.stderr
    assert not output.exists() and not journal.exists()
    assert [digest(path) for path in parts] == original_hashes
    started = time.monotonic()
    interrupted(cli, args)
    checkpoint = json.loads(invoke(cli, "status", journal, "--verify-json").stdout)
    assert checkpoint["completed"] == 1 and not checkpoint["done"]
    invoke(cli, "resume", journal, success=False)
    report = json.loads(invoke(cli, "resume", journal, "--yes").stdout)
    elapsed = time.monotonic() - started
    assert report["verified"] and report["mode"] == "MaxSpace"
    assert report["allocated_released_bytes"] >= original
    assert Path(report["game_folder"]).name == "Game"
    assert [Path(path).name for path in report["executables"]] == ["Game.exe"]
    assert [Path(path).name for path in report["archive_parts"]] == [path.name for path in parts]
    actual = {name: digest(output / name) for name in expected}
    assert actual == expected
    invoke(cli, "game-report", journal, "-o", report_dir / "game-report.json")
    (output / "Game/Fake.exe").write_bytes(b"alter")
    bad = json.loads(invoke(cli, "game-report", journal, success=False).stdout)
    assert [entry["member"] for entry in bad["files"] if not entry["verified"]] == ["Game/Fake.exe"]
    (report_dir / "cli.json").write_text(json.dumps({
        "result": "PASS", "binarySha256": digest(cli), "sourceBytes": original,
        "sourcePartSha256": original_hashes, "outputSha256": actual, "expectedSha256": expected,
        "elapsedSeconds": elapsed, "allocatedReleasedBytes": report["allocated_released_bytes"],
        "processTerminationCheckpoint": checkpoint, "missingMiddleAndFinalRefused": True,
        "destructiveConsentRequired": True, "sameSizeTamperDetected": True,
    }, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    if sys.argv[1] == "--gui-fixture":
        archive = Path(sys.argv[2])
        executable = bytearray(68)
        executable[:2] = b"MZ"
        executable[60] = 64
        executable[64:] = b"PE\0\0"
        with tarfile.open(archive, "x:gz") as writer:
            for name, data in [("Game/Game.exe", executable), ("Game/data.pak", b"generated data")]:
                entry = tarfile.TarInfo(name)
                entry.size = len(data)
                writer.addfile(entry, io.BytesIO(data))
    else:
        main(*map(Path, sys.argv[1:]))
