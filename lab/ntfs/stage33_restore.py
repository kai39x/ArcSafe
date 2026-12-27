"""Stage 33: restore generated archives through the Release CLI and independent readers."""
import argparse
import hashlib
import io
import json
import random
import struct
import subprocess
import tarfile
import tempfile
import zipfile
from pathlib import Path

from adaptive import execute
from stage31_release import zip_xz
from stage31_verify import ar


def sha(data):
    return hashlib.sha256(data).hexdigest()


def run(*args, cwd=None):
    result = subprocess.run([str(arg) for arg in args], cwd=cwd,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    assert result.returncode == 0, result.stdout.decode(errors="replace")
    return result.stdout.decode(errors="replace")


def packed(path, name):
    with zipfile.ZipFile(path) as reader:
        info = reader.getinfo(name)
        with path.open("rb") as source:
            source.seek(info.header_offset)
            header = source.read(30)
            names, extras = struct.unpack_from("<HH", header, 26)
            source.seek(names + extras, io.SEEK_CUR)
            return info.compress_type, source.read(info.compress_size)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli", type=Path)
    parser.add_argument("evidence", type=Path)
    parser.add_argument("--seven", type=Path, default=Path(r"C:\Program Files\7-Zip\7z.exe"))
    parser.add_argument("--rar", type=Path, default=Path(r"C:\Program Files\WinRAR\Rar.exe"))
    args = parser.parse_args()
    cli = args.cli.resolve()
    seven, rar = args.seven.resolve(), args.rar.resolve()
    assert seven.is_file() and rar.is_file()
    rng = random.Random(33033)
    data = {"first.bin": (rng.randbytes(8192) * 128), "second.bin": b"second" * 65536}
    cases = []
    with tempfile.TemporaryDirectory(prefix="ArcSafe-stage33-") as folder:
        for profile in ("stored", "deflate", "zip64", "lzma", "deflate64", "xz", "tar", "ar", "rar"):
            root = Path(folder) / profile
            root.mkdir()
            for name, payload in data.items():
                (root / name).write_bytes(payload)
            extension = profile if profile in ("tar", "ar", "rar") else "zip"
            archive = root / ("sample." + extension)
            if profile in ("stored", "deflate", "zip64", "lzma"):
                method = {"stored": zipfile.ZIP_STORED, "deflate": zipfile.ZIP_DEFLATED,
                          "zip64": zipfile.ZIP_DEFLATED, "lzma": zipfile.ZIP_LZMA}[profile]
                with zipfile.ZipFile(archive, "w", compression=method) as writer:
                    for name, payload in data.items():
                        with writer.open(name, "w", force_zip64=profile == "zip64") as stream:
                            stream.write(payload)
            elif profile == "deflate64":
                run(seven, "a", "-tzip", "-mm=Deflate64", archive, *data, cwd=root)
                assert packed(archive, "first.bin")[0] == 9
            elif profile == "xz":
                zip_xz(archive, data)
            elif profile == "tar":
                with tarfile.open(archive, "w", format=tarfile.USTAR_FORMAT) as writer:
                    for name, payload in data.items():
                        info = tarfile.TarInfo(name)
                        info.size = len(payload)
                        writer.addfile(info, io.BytesIO(payload))
            elif profile == "ar":
                archive.write_bytes(ar([(name + "/", payload) for name, payload in data.items()]))
            else:
                run(rar, "a", "-ma5", "-m3", "-qo-", "-ep", archive, *data, cwd=root)
            original = archive.read_bytes()
            packed_original = packed(archive, "first.bin") if extension == "zip" else None
            journal, out = root / "job.journal", root / "out"
            command = [str(x) for x in (cli, "extract", archive, "-o", out, "--journal", journal,
                                        "--mode", "max-space", "--yes", "--checkpoint-stdio")]
            log, killed = execute(command, lambda _, line: line.startswith("CHECKPOINT ") and line.endswith(" CutRecorded"))
            assert killed, "\n".join(log)
            source = archive.read_bytes()
            recorded = journal.read_bytes()
            assert len(source) < len(original)
            restored = root / ("remaining." + extension)
            run(cli, "restore", journal, "-o", restored)
            assert archive.read_bytes() == source and journal.read_bytes() == recorded
            tested = run(seven, "t", restored)
            extracted = root / "independent"
            run(seven, "x", restored, f"-o{extracted}", "-y")
            assert sorted(p.name for p in extracted.iterdir()) == ["first.bin"]
            assert (extracted / "first.bin").read_bytes() == data["first.bin"]
            if extension == "rar":
                run(rar, "t", restored)
            packed_restored = None
            if packed_original is not None:
                packed_restored = packed(restored, "first.bin")
                assert packed_restored == packed_original
            else:
                assert restored.read_bytes().startswith(source)
            run(cli, "resume", journal, "--yes")
            assert all((out / name).read_bytes() == content for name, content in data.items())
            cases.append({"profile": profile, "original_sha256": sha(original),
                          "retained_sha256": sha(source), "journal_sha256": sha(recorded),
                          "restored_sha256": sha(restored.read_bytes()),
                          "restored_bytes": restored.stat().st_size,
                          "original_packed_sha256": sha(packed_original[1]) if packed_original is not None else None,
                          "restored_packed_sha256": sha(packed_restored[1]) if packed_restored is not None else None,
                          "restored_payload_sha256": sha((extracted / "first.bin").read_bytes()),
                          "source_and_journal_preserved": True, "independent_test": tested,
                          "resume_verified": True})
            print(f"PASS {profile}", flush=True)
    args.evidence.parent.mkdir(parents=True, exist_ok=True)
    args.evidence.write_text(json.dumps({"cli_sha256": sha(cli.read_bytes()), "cases": cases}, indent=2), encoding="utf-8")


if __name__ == "__main__":
    main()
