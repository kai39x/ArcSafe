"""Verify Archive Manager's Windows portable CLI with independent readers."""

import argparse
import hashlib
import io
import json
from pathlib import Path
import stat
import struct
import subprocess
import tarfile
import tempfile
import zipfile


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def run(cli, *args, success=True):
    result = subprocess.run([str(cli), *map(str, args)], capture_output=True, timeout=60)
    if (result.returncode == 0) != success:
        raise AssertionError((args[0:2], result.returncode, result.stderr.decode("utf-8", "replace")))
    return result.stdout


def inputs(root):
    zip_data = io.BytesIO()
    with zipfile.ZipFile(zip_data, "w", zipfile.ZIP_DEFLATED) as writer:
        writer.writestr("inside.txt", b"nested through TAR")
    tar_data = io.BytesIO()
    with tarfile.open(fileobj=tar_data, mode="w", format=tarfile.USTAR_FORMAT) as writer:
        payload = zip_data.getvalue()
        child = tarfile.TarInfo("inner.zip")
        child.size = len(payload)
        child.mtime = 1717000000
        writer.addfile(child, io.BytesIO(payload))
    source = root / "source.zip"
    with zipfile.ZipFile(source, "w") as writer:
        writer.comment = b"independent archive comment"
        keep = zipfile.ZipInfo("docs/keep.txt", (2024, 8, 9, 10, 11, 12))
        keep.create_system = 3
        keep.external_attr = 0o100444 << 16
        keep.comment = b"member comment to preserve"
        keep.extra = struct.pack("<HH", 0xABCD, 4) + b"test"
        writer.writestr(keep, b"Archive Manager reference text")
        writer.writestr("drop.txt", b"excluded from ZIP copy")
        writer.writestr("binary.bin", bytes(range(64)))
        writer.writestr("payload.tar", tar_data.getvalue())
    add = root / "added.txt"
    add.write_bytes(b"addition from an ordinary file")
    links = root / "links.tar"
    with tarfile.open(links, "w", format=tarfile.USTAR_FORMAT) as writer:
        payload = b"regular TAR target"
        member = tarfile.TarInfo("original.txt")
        member.size = len(payload)
        member.mtime = 1700111111
        member.mode = 0o640
        writer.addfile(member, io.BytesIO(payload))
        for name, target, kind in [
            ("hard.txt", "original.txt", tarfile.LNKTYPE),
            ("outside.txt", "../../outside", tarfile.SYMTYPE),
            ("chain.txt", "hard.txt", tarfile.LNKTYPE),
        ]:
            entry = tarfile.TarInfo(name)
            entry.linkname = target
            entry.type = kind
            writer.addfile(entry)
    return source, add, links


def verify(cli, seven_zip, root):
    source, add, links = inputs(root)
    source_sha = digest(source)
    cases = {}
    rows = json.loads(run(cli, "manage", "list", source, "--find", ".txt", "--sort", "size", "--descending"))
    assert [row["name"] for row in rows] == ["docs/keep.txt", "drop.txt"]
    assert rows[0]["mode"] & 0o777 == 0o444 and rows[0]["modified_unix"]
    view = json.loads(run(cli, "manage", "preview", source, "docs/keep.txt"))
    assert view["content"] == "Archive Manager reference text"
    view = json.loads(run(cli, "manage", "preview", source, "binary.bin"))
    assert view["content"].startswith("00000000  00 01 02")
    cases["list_sort_search_and_preview"] = "PASS"

    copy = root / "edited.zip"
    args = ("manage", "edit", source, "-o", copy, "--remove", "drop.txt", "--add", add)
    run(cli, *args)
    with zipfile.ZipFile(source) as before, zipfile.ZipFile(copy) as after:
        assert set(after.namelist()) == {"docs/keep.txt", "binary.bin", "payload.tar", "added.txt"}
        assert after.testzip() is None and after.comment == before.comment
        for name in ("docs/keep.txt", "binary.bin", "payload.tar"):
            a, b = before.getinfo(name), after.getinfo(name)
            for field in ("date_time", "external_attr", "create_system", "comment", "extra"):
                assert getattr(a, field) == getattr(b, field), (name, field)
            assert before.read(name) == after.read(name)
        assert after.read("added.txt") == add.read_bytes()
    copy_sha = digest(copy)
    run(cli, *args, success=False)
    assert digest(copy) == copy_sha and digest(source) == source_sha
    run(seven_zip, "t", copy)
    cases["verified_zip_copy_metadata_and_existing_destination"] = "PASS"

    out = root / "nested"
    report = json.loads(run(cli, "manage", "unpack", copy, "-o", out, "--nested"))
    assert report["nested_archives"] == 2
    deepest = out / "payload.tar.unpacked" / "inner.zip.unpacked" / "inside.txt"
    assert deepest.read_bytes() == b"nested through TAR"
    assert (out / "payload.tar.unpacked/inner.zip").stat().st_mtime == 1717000000
    assert (out / "docs/keep.txt").stat().st_file_attributes & stat.FILE_ATTRIBUTE_READONLY
    assert (out / "added.txt").stat().st_mtime_ns == add.stat().st_mtime_ns
    cases["nested_zip_tar_zip_and_windows_metadata"] = "PASS"

    target = json.loads(run(cli, "manage", "preview", links, "outside.txt"))
    assert target["member"]["kind"] == "Symlink" and target["content"] == "../../outside"
    destination = root / "linked"
    run(cli, "manage", "unpack", links, "-o", destination, success=False)
    assert not destination.exists()
    report = json.loads(run(cli, "manage", "unpack", links, "-o", destination, "--skip-links"))
    assert report["hard_links_copied"] == 1 and set(report["skipped_links"]) == {"outside.txt", "chain.txt"}
    assert (destination / "hard.txt").read_bytes() == b"regular TAR target"
    assert not (destination / "hard.txt").samefile(destination / "original.txt")
    cases["links_inert_or_verified_copy"] = "PASS"

    secret = root / "password.txt"
    secret.write_bytes(b"Stage37GeneratedOnly")
    encrypted = root / "encrypted.zip"
    run(cli, "pack", add, "-o", encrypted, "--password-file", secret)
    run(cli, "manage", "preview", encrypted, "added.txt", success=False)
    view = json.loads(run(cli, "manage", "preview", encrypted, "added.txt", "--password-file", secret))
    assert view["content"] == "addition from an ordinary file"
    run(cli, "manage", "edit", encrypted, "-o", root / "no.zip", "--remove", "added.txt", success=False)
    assert not (root / "no.zip").exists()
    seven = root / "readable.7z"
    run(seven_zip, "a", seven, add)
    view = json.loads(run(cli, "manage", "preview", seven, "added.txt"))
    assert view["content"] == "addition from an ordinary file"
    cases["encrypted_zip_and_independent_7z_preview"] = "PASS"
    assert digest(source) == source_sha
    return {"result": "PASS", "cli_sha256": digest(cli), "cases": cases, "source_sha256": source_sha,
            "edited_zip_sha256": copy_sha, "nested_payload_sha256": digest(deepest)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("seven_zip", type=Path)
    parser.add_argument("scratch_parent", type=Path)
    parser.add_argument("report", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="stage37-manager-", dir=args.scratch_parent) as scratch:
        result = verify(args.cli.resolve(), args.seven_zip.resolve(), Path(scratch).resolve())
    args.report.parent.mkdir(parents=True, exist_ok=True)
    args.report.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    print(f"{len(result['cases'])} independent cases passed")


if __name__ == "__main__":
    main()
