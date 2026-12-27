"""Exercise the portable queue worker on two disposable NTFS fixture directories."""

import hashlib
import json
from pathlib import Path
import subprocess
import sys
import time
import zipfile


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def start_worker(executable, archive, output, limits):
    worker = subprocess.Popen(
        [executable, "--queue-worker"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
    )
    spec = {
        "job": {
            "archive": str(archive.resolve()),
            "output": str(output.resolve()),
            "state": "Waiting",
            "reserve_bytes": 0,
            "use_saved": False,
        },
        "limits": limits,
    }
    worker.stdin.write(json.dumps(spec) + "\n")
    worker.stdin.flush()
    return worker


def finish(worker, pause=False):
    # Keep the control pipe open until exit. EOF is a pause request.
    if pause:
        worker.stdin.write("pause\n")
        worker.stdin.flush()
    worker.wait(timeout=35)
    output = [json.loads(line) for line in worker.stdout]
    if worker.returncode != 0 or not output or "Finished" not in output[-1]:
        raise RuntimeError(f"Worker failed: {worker.returncode}, {output}, {worker.stderr.read()}")
    worker.stdin.close()
    worker.stdout.close()
    worker.stderr.close()
    return output


def main(executable, first, second, report):
    sources = {}
    for folder in (first, second):
        archive = folder / "fixture.zip"
        members = {"first.bin": b"A" * (4 << 20), "second.bin": b"B" * (4 << 20)}
        with zipfile.ZipFile(archive, "x", zipfile.ZIP_STORED) as bundle:
            for name, payload in members.items():
                bundle.writestr(name, payload)
        sources[folder] = (archive, digest(archive), {
            name: hashlib.sha256(payload).hexdigest() for name, payload in members.items()
        })

    limits = {"cpu_percent": 35, "memory_mib": 256, "read_mib": 4, "write_mib": 4}
    archive = sources[first][0]
    output = first / "worker-output"
    worker = start_worker(executable, archive, output, limits)
    initial = worker.stdout.readline()
    if not initial or "Progress" not in json.loads(initial):
        raise RuntimeError(f"Worker failed before progress: {initial}; {worker.stderr.read()}")
    time.sleep(0.4)
    stopped = finish(worker, pause=True)
    journal = output.with_suffix(".arcsafe-journal")
    if stopped[-1] != {"Finished": "Paused"} or not journal.is_file():
        raise RuntimeError(f"No resumable pause: {stopped}")
    start = time.monotonic()
    first_worker = start_worker(executable, archive, output, limits)
    second_worker = start_worker(executable, sources[second][0], second / "worker-output", limits)
    replies = [finish(first_worker), finish(second_worker)]
    elapsed = time.monotonic() - start
    if any(events[-1] != {"Finished": "Complete"} for events in replies) or elapsed < 3.6:
        raise RuntimeError(f"Workers failed limits/resume check: {elapsed}, {replies}")
    evidence = {"result": "PASS", "worker_sha256": digest(executable), "limits": limits,
                "elapsed_seconds": elapsed, "paused": stopped, "completion": replies, "outputs": {}}
    for folder, (source, before, members) in sources.items():
        actual = {name: digest(folder / "worker-output" / name) for name in members}
        if actual != members or digest(source) != before:
            raise RuntimeError(f"Source or output hash changed: {folder}")
        evidence["outputs"][str(folder)] = {"archive_sha256": before, "members": actual}
    report.write_text(json.dumps(evidence, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main(*map(Path, sys.argv[1:]))
