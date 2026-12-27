"""Run portable Recovery Center commands on generated files on a disposable NTFS disk."""
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import zipfile


def digest(data):
    return hashlib.sha256(data).hexdigest()


def invoke(cli, *args, expected=0):
    result = subprocess.run([cli, *map(str, args)], capture_output=True, text=True, timeout=45)
    if (result.returncode == 0) != (expected == 0):
        raise RuntimeError(f"{args}: {result.returncode} {result.stdout} {result.stderr}")
    return result.stdout


def generate(cli, folder):
    folder.mkdir()
    archive = folder / "source.zip"
    output = folder / "unpacked"
    first = b"A" * (2 << 20)
    second = b"B" * (2 << 20)
    with zipfile.ZipFile(archive, "x") as zip_file:
        zip_file.writestr("first.bin", first)
        zip_file.writestr("second.bin", second)
    original = archive.stat().st_size
    checkpoints = []
    with subprocess.Popen(
        [cli, "extract", archive, "-o", output, "--mode", "max-space", "--yes", "--checkpoint-stdio"],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
    ) as worker:
        try:
            for line in worker.stdout:
                if not line.startswith("CHECKPOINT"):
                    continue
                checkpoints.append(line.strip())
                if line.strip() == "CHECKPOINT 1 CutRecorded":
                    worker.kill()
                    worker.wait(timeout=15)
                    break
                worker.stdin.write("continue\n")
                worker.stdin.flush()
            else:
                raise RuntimeError(f"Did not reach the first cut: {worker.stderr.read()}")
        finally:
            if worker.poll() is None:
                worker.kill()

    retained = archive.read_bytes()
    published = (output / "second.bin").read_bytes()
    assert len(retained) < original and digest(published) == digest(second)
    journal = folder / "unpacked.arcsafe-journal"
    prefix = journal.read_bytes()
    suffix = b"\x04\x00\x00"
    with journal.open("ab") as stream:
        stream.write(suffix)
    return archive, journal, first, retained, prefix, suffix, checkpoints


def main(cli, root, report_dir):
    archive, journal, first, retained, prefix, suffix, checkpoints = generate(cli, root / "CLI")
    report_path = report_dir / "diagnostic.json"
    invoke(cli, "recovery", "diagnose", journal, "-o", report_path)
    report = json.loads(report_path.read_bytes())
    info = report["operation"]
    assert report["incomplete_tail_bytes"] == len(suffix)
    assert info["mode"] == "MaxSpace" and info["verified_frontier"] == len(retained)
    assert [item["state"] for item in info["files"]] == ["verified", "remaining"]
    assert info["restore_available"]
    backup = journal.with_suffix(".backup")
    invoke(cli, "recovery", "repair", journal, "--backup", backup)
    assert backup.read_bytes() == prefix + suffix and journal.read_bytes() == prefix
    destination = root / "CLI" / "retained.zip"
    invoke(cli, "restore", journal, "-o", destination)
    with zipfile.ZipFile(destination) as recovered:
        assert recovered.namelist() == ["first.bin"]
        assert digest(recovered.read("first.bin")) == digest(first)
    assert archive.read_bytes() == retained
    corrupted = prefix[:-1] + bytes([prefix[-1] ^ 1])
    journal.write_bytes(corrupted)
    refused = json.loads(invoke(cli, "recovery", "diagnose", journal))
    assert "checksum" in refused["journal_error"]
    invoke(cli, "recovery", "repair", journal, "--backup", journal.with_suffix(".refused"), expected=1)
    assert journal.read_bytes() == corrupted and not journal.with_suffix(".refused").exists()

    gui_archive, gui_journal, _, gui_retained, gui_prefix, gui_suffix, _ = generate(cli, root / "GUI")
    evidence = {
        "result": "PASS",
        "cliSha256": digest(cli.read_bytes()),
        "checkpoints": checkpoints,
        "backupSha256": digest(backup.read_bytes()),
        "repairedPrefixSha256": digest(prefix),
        "restoredPayloadSha256": digest(first),
        "retainedSourceSha256": digest(retained),
        "fullFrameCorruptionRefused": True,
        "gui": {
            "archive": str(gui_archive),
            "journal": str(gui_journal),
            "tornJournalSha256": digest(gui_prefix + gui_suffix),
            "cleanJournalSha256": digest(gui_prefix),
            "archiveSha256": digest(gui_retained),
        },
    }
    (report_dir / "cli.json").write_text(json.dumps(evidence, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main(*map(Path, sys.argv[1:]))
