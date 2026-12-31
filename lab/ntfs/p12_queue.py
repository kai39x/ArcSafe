"""Exercise the real Windows queue worker on disposable, generated NTFS files."""
import argparse
import contextlib
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading
import time
import zipfile


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def snapshot(folder):
    return {file.relative_to(folder).as_posix(): (file.stat().st_size, digest(file))
            for file in folder.rglob("*") if file.is_file()}


def after_kill(folder):
    # Windows may still be releasing file locks just after process teardown.
    for attempt in range(21):
        try:
            return snapshot(folder)
        except PermissionError:
            if attempt == 20:
                raise
            print("Waiting for file locks after child exit", flush=True)
            time.sleep(0.1)


def fixture(folder):
    folder.mkdir()
    source = folder / "source.zip"
    with zipfile.ZipFile(source, "x", zipfile.ZIP_STORED) as z:
        for i in range(3):
            z.writestr(zipfile.ZipInfo(f"item-{i}.bin"), bytes([65 + i]) * (4 << 20))
    with zipfile.ZipFile(source) as z:
        members = {n: (z.getinfo(n).file_size, hashlib.sha256(z.read(n)).hexdigest())
                   for n in z.namelist()}
    return source, members


@contextlib.contextmanager
def worker(exe, source, reserve=0, safe=False, read=0):
    job = dict(archive=str(source), output=str(source.parent / "out"),
               state="Waiting", reserve_bytes=reserve, use_saved=False)
    if not safe:
        job.update(mode="MaxSpace", state="AwaitingApproval")
    spec = dict(job=job, limits=dict(cpu_percent=0, memory_mib=0, read_mib=read, write_mib=0))
    with subprocess.Popen([exe, "--queue-worker"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          text=True, encoding="utf-8") as child:
        timeout = threading.Timer(90, child.kill)
        timeout.start()
        try:
            send(child, json.dumps(spec))
            yield child
        finally:
            timeout.cancel()
            if child.poll() is None:
                child.kill()
            child.wait(timeout=10)


def send(child, command):
    child.stdin.write(command + "\n")
    child.stdin.flush()


def event(child):
    line = child.stdout.readline()
    assert line, f"Worker exited early ({child.poll()})"
    return json.loads(line)


def review(child, resume=False, refreshed=False):
    msg = event(child)
    assert "Review" in msg, msg
    plan, changed = msg["Review"]
    assert changed == refreshed and (plan["completed"] is not None) == resume
    assert plan["total"] == 3 and plan["token"] and plan["free"] > 0
    return plan


def finish(child, result):
    while True:
        msg = event(child)
        if "Finished" in msg:
            state = msg["Finished"]
            assert state == result or (result == "Failed" and "Failed" in state), state
            assert child.wait(timeout=10) == 0
            return state
        assert msg == "Started" or "Progress" in msg, msg


def approve(child, plan):
    send(child, "approve " + plan["token"])


def run(exe, older, root):
    results = {}

    def ok(name, **details):
        results[name] = dict(result="PASS", **details)
        print("PASS", name, flush=True)

    def complete(src, expected, resume=False):
        with worker(exe, src) as child:
            plan = review(child, resume)
            approve(child, plan)
            finish(child, "Complete")
        assert snapshot(src.parent / "out") == expected and not src.exists()
        return plan["token"]

    src, expected = fixture(root / "cancel")
    before = snapshot(src.parent)
    for command in ("pause", "EOF"):
        with worker(exe, src) as child:
            plan = review(child)
            assert snapshot(src.parent) == before and not (src.parent / "out").exists()
            if command == "EOF":
                child.stdin.close()
            else:
                send(child, command)
            finish(child, "Paused")
        assert snapshot(src.parent) == before
        ok(command, original_sha256=digest(src))
    old_token = complete(src, expected)
    src, expected = fixture(root / "next")
    before = snapshot(src.parent)
    with worker(exe, src) as child:
        assert old_token != review(child)["token"]
        send(child, "approve " + old_token)
        finish(child, "Paused")
    assert before == snapshot(src.parent)
    ok("reject_previous_job", members=expected)
    with worker(exe, src, read=1) as child:
        assert "limits" in finish(child, "Failed")["Failed"]
    assert before == snapshot(src.parent)
    ok("reject_safe_only_bandwidth")
    with worker(exe, src, safe=True) as child:
        finish(child, "Complete")
    assert digest(src) == before[src.name][1] and snapshot(src.parent / "out") == expected
    ok("legacy_safe")
    before = snapshot(src.parent)
    with worker(exe, src) as child:
        finish(child, "Failed")
    assert snapshot(src.parent) == before
    ok("reject_safe_journal")

    for change in ("replace_identical", "changed_part", "destination", "capacity"):
        src, expected = fixture(root / change)
        reserve = 0
        if change == "changed_part":
            data = src.read_bytes()
            tail = src.with_suffix(".zip.002")
            src = src.rename(src.with_suffix(".zip.001"))
            src.write_bytes(data[:6 << 20])
            tail.write_bytes(data[6 << 20:])
        if change == "capacity":
            # Simulate pressure using a high keep-free threshold, never fill the disk.
            reserve = shutil.disk_usage(root).free - (48 << 20)
        with worker(exe, src, reserve) as child:
            plan = review(child)
            if change == "destination":
                (src.parent / "out").mkdir()
                (src.parent / "out" / "occupied").write_bytes(b"existing user file")
            elif change == "capacity":
                (src.parent / "temporary").write_bytes(b"x" * (64 << 20))
            elif change == "changed_part":
                assert len(plan["parts"]) == 2
                stat = tail.stat()
                with tail.open("r+b") as f:
                    f.write(b"x")
                os.utime(tail, ns=(stat.st_atime_ns, stat.st_mtime_ns))
            else:
                shutil.copy2(src, src.parent / "replacement")
                os.replace(src.parent / "replacement", src)
            changed = snapshot(src.parent)
            approve(child, plan)
            if change in ("replace_identical", "changed_part"):
                refreshed = review(child, refreshed=True)
                assert refreshed["token"] != plan["token"]
                approve(child, plan)
                finish(child, "Paused")
            else:
                finish(child, "Failed")
            assert snapshot(src.parent) == changed
            ok(change)
        if change == "changed_part":
            tail.write_bytes(data[6 << 20:])
            complete(src, expected)
            assert not tail.exists()
            ok("split_complete", members=expected)

    src, expected = fixture(root / "split-recovery")
    data = src.read_bytes()
    tail = src.with_suffix(".zip.002")
    src = src.rename(src.with_suffix(".zip.001"))
    src.write_bytes(data[:9 << 20])
    tail.write_bytes(data[9 << 20:])
    with worker(exe, src) as child:
        plan = review(child)
        approve(child, plan)
        assert event(child) == "Started"
        assert event(child) == {"Progress": [1, 3]}
        assert event(child) == {"Progress": [2, 3]}
        child.kill()
        child.wait(timeout=10)
    assert not tail.exists()
    retained = after_kill(src.parent)
    with worker(exe, src) as child:
        resumed = review(child, resume=True)
        assert len(resumed["parts"]) == 1
        approve(child, plan)
        finish(child, "Paused")
    assert snapshot(src.parent) == retained
    complete(src, expected, resume=True)
    ok("split_resume_missing_consumed_tail", retained=retained, members=expected)

    for progress in (1, 2):
        src, expected = fixture(root / f"kill-{progress}")
        original = digest(src)
        with worker(exe, src) as child:
            plan = review(child)
            approve(child, plan)
            assert event(child) == "Started"
            for index in range(1, progress+1):
                assert event(child) == {"Progress": [index, 3]}
            child.kill()
            child.wait(timeout=10)
        retained = after_kill(src.parent)
        assert (retained[src.name][1] == original) == (progress == 1)
        with worker(exe, src) as child:
            resumed = review(child, resume=True)
            assert resumed["completed"] == progress - 1
            approve(child, plan)
            finish(child, "Paused")
        assert snapshot(src.parent) == retained
        if progress == 2:
            published = src.parent / "out" / "item-2.bin"
            with worker(exe, src) as child:
                resumed = review(child, resume=True)
                with published.open("r+b") as f:
                    f.write(b"X")
                modified = snapshot(src.parent)
                approve(child, resumed)
                assert "output" in finish(child, "Failed")["Failed"].lower()
            assert snapshot(src.parent) == modified
            with published.open("r+b") as f:
                f.write(b"C")
            assert snapshot(src.parent) == retained
            ok("reject_modified_output_after_resume_review")
        complete(src, expected, resume=True)
        ok(f"kill_at_file_{progress}_resume", retained=retained, members=expected)

    # Create an old journal exactly at an engine release boundary.
    src, expected = fixture(root / "old")
    with subprocess.Popen([older, "extract", src, "-o", src.parent / "out", "--mode", "max-space",
                           "--yes", "--checkpoint-stdio"], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, text=True, encoding="utf-8") as child:
        timeout = threading.Timer(90, child.kill)
        timeout.start()
        try:
            for line in child.stdout:
                if line.strip() == "CHECKPOINT 1 Truncated":
                    child.kill()
                    break
                if line.startswith("CHECKPOINT "):
                    send(child, "continue")
            else:
                raise AssertionError("Missing legacy cut checkpoint")
        finally:
            timeout.cancel()
            if child.poll() is None:
                child.kill()
    retained = after_kill(src.parent)
    complete(src, expected, resume=True)
    ok("older_journal_after_cut", retained=retained, members=expected)
    return results


def main():
    parser = argparse.ArgumentParser()
    for option in ("worker", "older", "work", "report"):
        parser.add_argument("--" + option, required=True, type=Path)
    args = parser.parse_args()
    if not __debug__ or shutil.disk_usage(args.work).free < (2 << 30):
        raise RuntimeError("Enable assertions and provide at least 2 GiB free")
    with tempfile.TemporaryDirectory(dir=args.work, prefix="p12-") as scratch:
        results = run(args.worker.resolve(), args.older.resolve(), Path(scratch).resolve())
    with args.report.open("x", encoding="utf-8") as out:
        json.dump(dict(worker_sha256=digest(args.worker), older_sha256=digest(args.older),
                       cases=results), out, indent=2)
        out.write("\n")


if __name__ == "__main__":
    main()
