"""Generated encrypted ZIP, 7z and RAR Safe and authenticated ZIP AES cut tests."""

import argparse
import hashlib
import json
from pathlib import Path
import random
import secrets
import shutil
import subprocess
import tempfile
import zipfile

from adaptive import execute, hash_file, status
from hole_punch import allocation, run
from verification import frames

SEVEN = Path(r"C:\Program Files\7-Zip\7z.exe")
RAR = Path(r"C:\Program Files\WinRAR\rar.exe")
MIB = 1024 * 1024
SAFE_PROFILES = (
    ("zip-aes", "zip", ["-mem=AES256"], False),
    ("zip-crypto", "zip", ["-mem=ZipCrypto"], False),
    ("zip-aes-split", "zip", ["-mem=AES256"], True),
    ("zip-crypto-split", "zip", ["-mem=ZipCrypto"], True),
    ("7z-aes", "7z", ["-mhe=off"], False),
    ("7z-headers", "7z", ["-mhe=on"], False),
    ("7z-split", "7z", ["-mhe=on"], True),
    ("rar-aes", "rar", [], False),
    ("rar-headers", "rar", [], False),
    ("rar-split", "rar", [], True),
)


def generate(root, inputs, profile, fmt, flags, split, password, large=False):
    root.mkdir()
    archive = root / ("sample." + fmt)
    volumes = ["-v1m" if large else "-v64k"] if split else []
    names = sorted(p.name for p in inputs.iterdir())
    if fmt == "rar":
        crypt = "-p" if profile == "rar-aes" else "-hp"
        command = [RAR, "a", "-ma5", "-m0", "-idq", crypt + password, *volumes, archive, *names]
    else:
        command = [SEVEN, "a", "-t" + fmt, "-p" + password, *flags, *volumes, archive, *names]
    # CalledProcessError includes the generator command and its test password.
    result = subprocess.run(command, cwd=inputs, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    if result.returncode:
        raise RuntimeError(f"{profile} generator exited with {result.returncode}")
    return sorted(root.glob("sample.*"))


def copy_set(parts, dest, distributed=False):
    paths = []
    for index, part in enumerate(parts):
        folder = dest / ("other folder" if distributed and index % 2 else "archive")
        folder.mkdir(exist_ok=True)
        paths.append(Path(shutil.copyfile(part, folder / part.name)))
    return paths


def selected(parts, distributed=False):
    archive = parts[1] if len(parts) > 1 else parts[0]
    extra = []
    if distributed:
        for part in parts:
            if part != archive:
                extra += ["--rar-part", part]
    return archive, extra


def hashes(parts):
    return {p.name: hash_file(p) if p.is_file() else None for p in parts}


def output_hashes(output, expected):
    return {name: hash_file(output / name) for name in expected if (output / name).is_file()}


def fail(command):
    result = subprocess.run(command, capture_output=True, text=True, errors="replace")
    assert result.returncode != 0, result.stdout + result.stderr
    return {"exit": result.returncode, "detail": result.stderr.strip()}


def safe_case(cli, case, parts, expected, profile, pwfile, wrong):
    distributed = profile == "rar-split"
    parts = copy_set(parts, case, distributed)
    archive, extra = selected(parts, distributed)
    before = hashes(parts)
    output, journal = case / "out", case / "job.journal"
    common = [archive, *extra]
    args = [*common, "-o", output, "--journal", journal]
    evidence = {"profile": profile, "source_before": before}
    evidence["missing_password"] = fail([cli, "extract", *args])
    assert not output.exists() and hashes(parts) == before
    evidence["wrong_password"] = fail([cli, "extract", *args, "--password-file", wrong])
    assert not output.exists() and hashes(parts) == before
    listing = json.loads(run(cli, "list", *common, "--json", "--password-file", pwfile))
    assert {entry["path"] for entry in listing["entries"]} == set(expected)
    assert "Healthy" in run(cli, "verify", *common, "--password-file", pwfile)
    if journal.exists():
        run(cli, "resume", journal, "--password-file", pwfile)
    else:
        run(cli, "extract", *args, "--password-file", pwfile)
    assert status(cli, journal)["done"] and output_hashes(output, expected) == expected
    assert hashes(parts) == before
    assert pwfile.read_bytes() not in journal.read_bytes()
    run(cli, "extract", *common, "-o", case / "selection", "--select", "alpha.bin", "--password-file", pwfile)
    assert output_hashes(case / "selection", expected) == {"alpha.bin": expected["alpha.bin"]}
    refusal = [cli, "extract", *common, "-o", case / "refused", "--mode", "max-space", "--yes", "--password-file", pwfile]
    if profile.startswith("zip-aes"):
        # Automatic Max-Space can select authenticated AES. Plain EOF cannot.
        refusal.append("--eof-only")
    if profile.startswith("zip-crypto"):
        refusal.append("--encrypted-zip")
    if profile == "rar-split":
        refusal.append("--rar-split")
    evidence["destructive_refusal"] = fail(refusal)
    assert hashes(parts) == before and not (case / "refused").exists()
    evidence.update(source_after=hashes(parts), output_sha256=expected, final_checkpoint=status(cli, journal), final_journal_sha256=hash_file(journal))
    # Corrupt only this disposable source copy, away from its initial framing.
    altered = parts[len(parts)//2]
    content = bytearray(altered.read_bytes())
    content[len(content)//2] ^= 1
    altered.write_bytes(content)
    damaged = hashes(parts)
    evidence["corruption_refusal"] = fail([cli, "verify", *common, "--password-file", pwfile])
    assert hashes(parts) == damaged
    evidence["result"] = "PASS"
    return evidence, journal


def max_case(cli, case, reference, expected, pwfile, wrong, point):
    parts = copy_set(reference, case)
    archive, _ = selected(parts)
    output, journal = case / "out", case / "job.journal"
    before = hashes(parts)
    initial = sum(allocation(p) for p in parts)
    args = [archive,"-o",output,"--journal",journal,"--mode","max-space","--encrypted-zip","--yes"]
    # Password or authentication failure must precede journal creation and any cut.
    incorrect = fail([cli,"extract",*args,"--password-file",wrong])
    assert hashes(parts) == before and not journal.exists() and not output.exists()
    log,killed = execute([cli,"extract",*args,"--password-file",pwfile,"--checkpoint-stdio"],
                         lambda channel,line: channel == "stdout" and line.startswith("CHECKPOINT ") and line.split()[-1] == point)
    assert killed, "\n".join(log)
    state = status(cli,journal)
    raw,records,torn = frames(journal)
    assert raw[:9] == b"ARCSAFE\x10\n" and pwfile.read_bytes() not in raw
    if point == "JournalMidWrite":
        assert torn > 4
    actual = hashes(parts)
    missing = False
    for original,part in zip(reference,parts):
        if not part.exists():
            missing = True
            continue
        assert not missing and original.read_bytes().startswith(part.read_bytes())
    published = output_hashes(output,expected)
    assert all(expected[n] == h for n,h in published.items())
    released = initial - sum(allocation(p) for p in parts if p.exists())
    wrong_resume = fail([cli,"resume",journal,"--yes","--password-file",wrong])
    assert hashes(parts) == actual and output_hashes(output,expected) == published
    if point == "CutRecorded":
        assert released > 0
        restored = case / "restored.zip"
        run(cli,"restore",journal,"-o",restored,"--password-file",pwfile)
        with zipfile.ZipFile(restored) as z:
            assert z.testzip() is None and set(z.namelist()) == set(expected)-set(published)
            for name in z.namelist():
                assert hashlib.sha256(z.read(name)).hexdigest() == expected[name]
    run(cli,"resume",journal,"--yes","--password-file",pwfile)
    final = status(cli,journal)
    assert final["done"] and output_hashes(output,expected) == expected
    assert parts[0].exists() and parts[0].stat().st_size == 0 and all(not p.exists() for p in parts[1:])
    return {"result":"PASS","point":point,"source_before":before,"source_at_stop":actual,"published_at_stop":published,
            "wrong_password":incorrect,"wrong_resume":wrong_resume,"checkpoint":state,"torn_journal_bytes":torn,
            "journal_at_stop_sha256":hashlib.sha256(raw).hexdigest(),"source_allocation_initial":initial,
            "source_allocation_released_at_stop":released,"final_output_sha256":expected,"final_checkpoint":final,
            "final_source":hashes(parts),"final_allocation_released":initial-sum(allocation(p) for p in parts if p.exists()),
            "final_journal_sha256":hash_file(journal),"log":log},raw,journal


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("evidence", type=Path)
    args = parser.parse_args()
    cli, evidence = args.cli.resolve(), args.evidence.resolve()
    evidence.mkdir(parents=True,exist_ok=False)
    rows = []
    with tempfile.TemporaryDirectory(prefix="arcsafe-stage28-") as temp:
        root = Path(temp)
        password = secrets.token_hex(20)
        pwfile,wrong = root/"password.txt",root/"wrong.txt"
        pwfile.write_text(password,encoding="ascii")
        wrong.write_text(secrets.token_hex(20),encoding="ascii")
        inputs = root/"input"
        inputs.mkdir()
        rng = random.Random(28)
        (inputs/"alpha.bin").write_bytes(rng.randbytes(300_000))
        (inputs/"beta.txt").write_bytes(b"ArcSafe stage 28\n" * 5000)
        expected = {p.name:hash_file(p) for p in inputs.iterdir()}
        for profile,fmt,flags,split in SAFE_PROFILES:
            parts = generate(root/profile,inputs,profile,fmt,flags,split,password)
            with tempfile.TemporaryDirectory(dir=root) as case:
                result,journal = safe_case(cli,Path(case),parts,expected,profile,pwfile,wrong)
                (evidence/(profile+".json")).write_text(json.dumps(result,indent=2))
                shutil.copyfile(journal,evidence/(profile+".final.journal"))
            rows.append({"profile":profile,"mode":"Safe","result":"PASS"})
            print(profile,"Safe PASS",flush=True)
        large = root/"large"
        large.mkdir()
        (large/"alpha.bin").write_bytes(rng.randbytes(2*MIB+32768))
        (large/"beta.bin").write_bytes(rng.randbytes(3*MIB+65536))
        expected = {p.name:hash_file(p) for p in large.iterdir()}
        for profile,method,split in [("aes-stored-max","-mx=0",False),("aes-deflate-max","-mx=1",False),("aes-split-max","-mx=1",True)]:
            parts = generate(root/profile,large,profile,"zip",["-mem=AES256",method],split,password,True)
            points = ["StageWriting","JournalMidWrite","Published","CutSynced","CutRecorded"]
            points += ["PartTruncated","PartSynced","PartDeleted"] if split else ["BeforeTruncate","Truncated"]
            for point in points:
                with tempfile.TemporaryDirectory(dir=root) as case:
                    result,cold,journal = max_case(cli,Path(case),parts,expected,pwfile,wrong,point)
                    label = profile+"-"+point
                    (evidence/(label+".json")).write_text(json.dumps(result,indent=2))
                    (evidence/(label+".cold.journal")).write_bytes(cold)
                    shutil.copyfile(journal,evidence/(label+".final.journal"))
                    rows.append({"profile":profile,"mode":"Max-Space","point":point,"result":"PASS","released":result["source_allocation_released_at_stop"]})
                    print(label,"PASS",result["source_allocation_released_at_stop"],flush=True)
    (evidence/"summary.json").write_text(json.dumps({"cli_sha256":hash_file(cli),"cases":rows},indent=2))
    (evidence/"SHA256SUMS.txt").write_text("".join(f"{hash_file(p)}  {p.name}\n" for p in sorted(evidence.iterdir()) if p.is_file()))
    print(len(rows),"cases passed")


if __name__ == "__main__":
    main()
