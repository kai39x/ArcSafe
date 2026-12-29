"""P15: exercise encrypted extraction, refusals and process recovery on NTFS."""

import argparse
import io
import json
import os
from pathlib import Path
import random
import re
import secrets
import shutil
import subprocess
import tempfile
import zipfile

from adaptive import execute, hash_file
from encrypted_archives import SAFE_PROFILES, copy_set, generate, hashes, selected


def manifest(folder):
    return {p.relative_to(folder).as_posix(): [p.stat().st_size, hash_file(p)]
            for p in sorted(folder.rglob("*")) if p.is_file()}


class Audit:
    def __init__(self, root, cli):
        self.root = root
        self.cli = cli
        self.counts = {}
        self.patterns = []
        for name in ("right", "wrong"):
            token = secrets.token_hex(20)
            (root / name).write_bytes(token.encode())
            self.patterns.extend(token.encode(enc) for enc in ("ascii", "utf-16-le", "utf-16-be"))

    def scan(self, channel, data):
        if any(pattern in data for pattern in self.patterns):
            raise RuntimeError("Test credential found in " + channel)
        self.counts[channel] = self.counts.get(channel, 0) + 1

    def journal(self, job):
        if job.exists():
            self.scan("journal", job.read_bytes())
            return hash_file(job)
        return None

    def run(self, job, *args, refused=False, point=None, cli=None):
        command = [cli or self.cli, *args]
        if point:
            def stop(channel, line):
                if point == "second-file":
                    return channel == "stderr" and line.startswith("[2/3]")
                return channel == "stdout" and line == f"CHECKPOINT 1 {point}"

            try:
                lines, killed = execute(command, stop)
            except (AssertionError, subprocess.SubprocessError):
                raise RuntimeError("Failed to stop at " + point) from None
            self.scan("process_log", "\n".join(lines).encode())
            assert killed, point
        else:
            env = os.environ.copy()
            timing = job.parent / "timing.json"
            measured = args[0] in ("extract", "resume")
            if measured:
                env["ARCSAFE_TIMINGS"] = str(timing)
            proc = subprocess.run(command, capture_output=True, env=env, timeout=90)
            self.scan("stdout", proc.stdout)
            self.scan("stderr", proc.stderr)
            if measured:
                raw = timing.read_bytes()
                self.scan("timings", raw)
                assert json.loads(raw)["command_succeeded"] == (proc.returncode == 0)
                timing.unlink()
            detail = proc.stderr.decode("utf8", "replace").strip().splitlines()
            message = detail[-1].replace("\\\\?\\", "").replace(str(self.root), "<lab>") if detail else ""
            assert not re.search(r"[a-zA-Z]:[\\/]", message)
            if refused:
                assert proc.returncode in (1, 4, 5, 6), (proc.returncode, message)
            else:
                assert proc.returncode == 0, (args[0], message)
        self.journal(job)
        if refused:
            return {"exit": proc.returncode, "message": message}
        if not point:
            return proc.stdout


def exercise(audit, originals, profile, reference, mode, case, point=None, older=None):
    safe = mode == "safe"
    eligible = profile.startswith("zip-aes")
    distributed = profile == "rar-split"
    with tempfile.TemporaryDirectory(dir=audit.root) as folder:
        folder = Path(folder)
        parts = copy_set(originals, folder, distributed)
        archive, extra = selected(parts, distributed)
        job, out = folder / "job", folder / "out"
        row = {"mode": mode, "case": case, "point": point, "refused": {}}
        if case == "damaged":
            target = parts[len(parts) // 2]
            data = bytearray(target.read_bytes())
            data[len(data) // 2] ^= 1
            target.write_bytes(data)
        before = hashes(parts)
        row["before"] = before
        right = ["--password-file", audit.root / "right"]
        wrong = ["--password-file", audit.root / "wrong"]
        key = {"missing": [], "wrong": wrong}.get(case, right)
        start = ["extract", archive, *extra, "-o", out, "--journal", job]
        yes = [] if safe else ["--yes"]
        if not safe:
            start += ["--mode", "max-space"]
            if point or case == "explicit":
                start += ["--encrypted-zip"]

        def reject(label, *args):
            error = audit.run(job, *args, refused=True)
            row["refused"][label] = error
            if label.startswith("no_consent"):
                assert error["exit"] == 1 and "--yes" in error["message"], error
            elif label == "unsupported" and case in ("right", "explicit"):
                assert error["exit"] == 6, error
            elif label in ("wrong", "wrong_resume", "wrong_verify", "damaged", "damaged_verify") and (
                    profile.startswith("zip-") or profile.startswith("7z-")):
                assert error["exit"] == 5 and "password" in error["message"].lower(), error
                assert "damaged" in error["message"] and "password is incorrect" not in error["message"]

        def checkpoint():
            state = json.loads(audit.run(job, "status", job, "--verify-json"))
            report = audit.run(job, "recovery", "diagnose", job)
            audit.scan("recovery_json", report)
            json.loads(report)
            return state

        if safe:
            if case in ("missing", "wrong", "damaged"):
                reject(case + "_verify", "verify", archive, *extra, *key)
            elif not point:
                assert b"Healthy" in audit.run(job, "verify", archive, *extra, *key)
                listing = audit.run(job, "list", archive, *extra, "--json", *key)
                assert sorted(e["path"] for e in json.loads(listing)["entries"]) == sorted(reference)
            assert hashes(parts) == before

        if case in ("missing", "wrong", "damaged", "no_consent") or (not safe and not eligible):
            reason = "unsupported" if not safe and not eligible else case
            reject(reason, *start, *([] if case == "no_consent" else yes), *key)
            assert not out.exists() and (safe or not job.exists())
            assert hashes(parts) == before
            row.update(after=hashes(parts), journal=audit.journal(job), published={})
            return row

        if point:
            control = [] if safe else ["--checkpoint-stdio"]
            audit.run(job, *start, *yes, *key, *control, point=point, cli=older)
            state = checkpoint()
            assert not state["done"], state
            if point in ("BeforeTruncate", "Truncated", "PartTruncated"):
                assert state["completed"] == 0 and state["pending"] == "Published", state
            else:
                assert state["completed"] == 1, state
            published = {n: digest for n, digest in manifest(out).items()
                         if not n.startswith(".arcsafe-")}
            assert len(published) == 1 and published.items() <= reference.items()
            stopped = hashes(parts)
            if safe or point == "BeforeTruncate":
                assert stopped == before
            else:
                assert stopped != before
                prefix = b"".join(p.read_bytes() for p in parts if p.exists())
                assert prefix and b"".join(p.read_bytes() for p in originals).startswith(prefix)
            row.update(stopped=stopped, checkpoint=state, published_at_stop=published,
                       journal_at_stop=audit.journal(job), older=bool(older))
            resume = ["resume", job]
            attempts = [("missing_resume", yes), ("wrong_resume", [*yes, *wrong])]
            if not safe:
                attempts.append(("no_consent_resume", right))
            for label, flags in attempts:
                snapshot = (hashes(parts), manifest(out), hash_file(job))
                reject(label, *resume, *flags)
                assert snapshot == (hashes(parts), manifest(out), hash_file(job)), label
            audit.run(job, *resume, *yes, *right)
        else:
            audit.run(job, *start, *yes, *key)
        final = checkpoint()
        outputs = manifest(out)
        assert final["done"] and final["completed"] == len(reference) and outputs == reference
        if safe:
            assert hashes(parts) == before
        else:
            assert parts[0].stat().st_size == 0 and not any(p.exists() for p in parts[1:])
        row.update(after=hashes(parts), journal=audit.journal(job), published=outputs, final=final)
        return row


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("--older", type=Path, required=True)
    parser.add_argument("--work", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    if not __debug__ or os.name != "nt":
        parser.error("Run on Windows with Python assertions enabled")
    args.work.mkdir(exist_ok=True, parents=True)
    if args.report.exists() or shutil.disk_usage(args.work).free < 1024 ** 3:
        parser.error("Use a new report path and at least 1 GiB of free space")
    os.environ.pop("ARCSAFE_TIMINGS", None)
    with tempfile.TemporaryDirectory(dir=args.work.resolve()) as folder:
        root = Path(folder)
        audit = Audit(root, args.cli.resolve())
        inputs = root / "input"
        inputs.mkdir()
        rng = random.Random(1515)
        for name, size in (("a.bin", 32), ("b.bin", 64), ("c.bin", 48)):
            chunk = rng.randbytes(16 * 1024)
            (inputs / name).write_bytes(chunk * 2 + rng.randbytes(size * 1024))
        expected = manifest(inputs)
        results = {"cli": hash_file(args.cli), "older": hash_file(args.older),
                   "expected": expected, "profiles": {}, "scans": audit.counts}
        profiles = [*SAFE_PROFILES, ("zip-aes-stored", "zip", ["-mem=AES256", "-mx=0"], False)]
        for name, fmt, flags, split in profiles:
            try:
                parts = generate(root / name, inputs, name, fmt, flags, split,
                                 (root / "right").read_text())
            except (OSError, subprocess.SubprocessError):
                raise RuntimeError("Fixture generation failed for " + name) from None
            assert (len(parts) > 1 if split else len(parts) == 1)
            original = hashes(parts)
            rows = []
            results["profiles"][name] = rows
            if fmt == "zip":
                # Check the inventory independently without reading encrypted payloads.
                with zipfile.ZipFile(io.BytesIO(b"".join(p.read_bytes() for p in parts))) as z:
                    assert sorted(z.namelist()) == sorted(expected)
                    assert all(e.flag_bits & 1 for e in z.infolist())
            for mode in ("safe", "max-space"):
                def run(case, point=None, older=None):
                    rows.append(exercise(audit, parts, name, expected, mode, case, point, older))

                for case in ("missing", "wrong", "damaged", "right"):
                    run(case)
                if mode == "safe":
                    run("interrupted", "second-file")
                elif name.startswith("zip-aes"):
                    run("no_consent")
                    run("explicit")
                    run("interrupted", "BeforeTruncate")
                    run("interrupted", "PartTruncated" if split else "Truncated")
                    run("interrupted", "CutRecorded", args.older.resolve())
                    if split:
                        run("interrupted", "PartDeleted")
                elif name.startswith("zip-crypto"):
                    run("explicit")
                print(name, mode, "PASS", flush=True)
            assert hashes(parts) == original
        audit.scan("report", json.dumps(results).encode())
        with args.report.open("x", encoding="utf8") as output:
            json.dump(results, output, indent=2)
            output.write("\n")


if __name__ == "__main__":
    main()
