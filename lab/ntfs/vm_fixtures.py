"""Generate phase fixtures for an isolated Windows VM case."""

import argparse
import json
from pathlib import Path
from random import Random
import struct
import subprocess
import zipfile

from verification import make_reference, source_hashes
from rar_advanced import make_rar, MIB
from adaptive import hash_file

AES_PROFILES = ("aes-zip", "aes-zip-split", "aes-zip64", "aes-zip64-split")
RAR_PROFILES = ("split-stored", "split-compressed", "stored-hole", "stored-stream", "stored-adaptive")
TAR_PROFILES = tuple(f"tar-{codec}-{layout}" for codec in ("gz", "bz2", "xz", "zst") for layout in ("multi", "single"))
SINGLE_PROFILES = tuple(f"file-{codec}-{layout}" for codec in ("gz", "bz2", "xz", "zst") for layout in ("multi", "single"))
EXTENDED_PROFILES = ("ar", "xz.zip", "xz.zip64")
FIXTURE_PASSWORD = "ArcSafe28-power-lab-generated"


def promote_zip64(data):
    """Use explicit ZIP64 size/offset fields and end records around unchanged AES bytes."""
    from io import BytesIO

    local = bytearray()
    central = bytearray()
    with zipfile.ZipFile(BytesIO(data)) as archive:
        entries = archive.infolist()
        at = archive.start_dir
        for entry in entries:
            offset = entry.header_offset
            header = bytearray(data[offset:offset + 30])
            assert header[:4] == b"PK\x03\x04" and not entry.flag_bits & 8
            name_len, extra_len = struct.unpack_from("<HH", header, 26)
            name = data[offset + 30:offset + 30 + name_len]
            extra = data[offset + 30 + name_len:offset + 30 + name_len + extra_len]
            payload = offset + 30 + name_len + extra_len
            new_offset = len(local)
            wide = struct.pack("<HHQQ", 1, 16, entry.file_size, entry.compress_size)
            struct.pack_into("<II", header, 18, 0xffffffff, 0xffffffff)
            struct.pack_into("<H", header, 28, extra_len + len(wide))
            local.extend(header + name + extra + wide + data[payload:payload + entry.compress_size])
            record = bytearray(data[at:at + 46])
            assert record[:4] == b"PK\x01\x02"
            n, x, comment = struct.unpack_from("<HHH", record, 28)
            assert data[at + 46:at + 46 + n] == name
            rest = data[at + 46:at + 46 + n + x]
            note = data[at + 46 + n + x:at + 46 + n + x + comment]
            wide = struct.pack("<HHQQQ", 1, 24, entry.file_size, entry.compress_size, new_offset)
            struct.pack_into("<II", record, 20, 0xffffffff, 0xffffffff)
            struct.pack_into("<H", record, 30, x + len(wide))
            struct.pack_into("<I", record, 42, 0xffffffff)
            central.extend(record + rest + wide + note)
            at += 46 + n + x + comment
    start = len(local)
    end = start + len(central)
    count = len(entries)
    return bytes(local + central) + struct.pack("<IQHHIIQQQQ", 0x06064b50, 44, 51, 51, 0, 0, count, count, len(central), start) + struct.pack("<IIQI", 0x07064b50, 0, end, 1) + struct.pack("<IHHHHIIH", 0x06054b50, 0, 0, 0xffff, 0xffff, 0xffffffff, 0xffffffff, 0)


def aes_reference(root, profile):
    root = root.resolve()
    inputs = root / "inputs"
    inputs.mkdir()
    rng = Random(28)
    for name, size in (("alpha.bin", 1_200_000), ("beta.bin", 2_600_000), ("gamma.bin", 3_100_000)):
        # Each fixture has enough encrypted payload to span multiple physical volumes.
        data = rng.randbytes(size // 2)
        (inputs / name).write_bytes(data + bytes(size - len(data)))
    seven = Path(r"C:\Program Files\7-Zip\7z.exe")
    archive = root / "generated.zip"
    for method, names in [("Copy", ["alpha.bin", "gamma.bin"]), ("Deflate", ["beta.bin"])]:
        subprocess.run([seven, "a", "-tzip", "-mem=AES256", "-p" + FIXTURE_PASSWORD,
                        "-mm=" + method, archive, *names], cwd=inputs, check=True, stdout=subprocess.DEVNULL)
    data = archive.read_bytes()
    if "zip64" in profile:
        data = promote_zip64(data)
        archive.write_bytes(data)
    with zipfile.ZipFile(archive) as index:
        methods = {}
        for entry in index.infolist():
            assert entry.compress_type == 99 and entry.flag_bits & 1
            extra = entry.extra
            while extra:
                field, size = struct.unpack_from("<HH", extra)
                if field == 0x9901:
                    methods[entry.filename] = struct.unpack_from("<H", extra, 9)[0]
                extra = extra[4 + size:]
        assert methods == {"alpha.bin": 0, "beta.bin": 8, "gamma.bin": 0}, methods
    subprocess.run([seven, "t", "-p" + FIXTURE_PASSWORD, archive], check=True, stdout=subprocess.DEVNULL)
    folder = root / "archive"
    folder.mkdir()
    if profile.endswith("split"):
        parts = []
        for index, offset in enumerate(range(0, len(data), MIB), 1):
            part = folder / f"sample.zip.{index:03}"
            part.write_bytes(data[offset:offset + MIB])
            parts.append(part)
        assert len(parts) >= 3
    else:
        parts = [folder / "sample.zip"]
        parts[0].write_bytes(data)
    archive.unlink()
    (root / "password.txt").write_text(FIXTURE_PASSWORD, encoding="ascii")
    (root / "wrong-password.txt").write_text("deliberately-wrong-generated-password", encoding="ascii")
    return {"phase": 28, "profile": profile, "zip64": "zip64" in profile, "aes_methods": methods,
            "parts": [str(p.relative_to(root)) for p in parts],
            "selected": str(parts[1 if len(parts) > 1 else 0].relative_to(root)),
            "sourceHashes": {str(p.relative_to(root)): hash_file(p) for p in parts},
            "expected": {p.name: hash_file(p) for p in inputs.iterdir()},
            "flags": ["--encrypted-zip", "--password-file", "password.txt"]}


def rar_reference(root, profile):
    inputs = root / "inputs"
    inputs.mkdir()
    split = profile in ("split-stored", "split-compressed")
    if split:
        rng = Random(27)
        for name, size in (("a.bin", 800_000), ("b.bin", 3_500_000), ("c.bin", 1_300_000)):
            (inputs / name).write_bytes(rng.randbytes(size))
    elif profile == "stored-hole":
        for name, size in (("first.bin", 9), ("second.bin", 10)):
            (inputs / name).write_bytes(bytes([size]) * size * MIB)
    else:
        (inputs / "large.bin").write_bytes(b"X" * 130 * MIB)
    original = make_rar(Path(r"C:\Program Files\WinRAR\rar.exe"), root / "generated", inputs,
                        "m3" if profile == "split-compressed" else "m0", split=split)
    parts = []
    for index, part in enumerate(original):
        parent = root / ("other folder" if split and index % 2 else "archive")
        parent.mkdir(exist_ok=True)
        target = parent / part.name
        part.rename(target)
        parts.append(target)
    selected = parts[1] if split else parts[0]
    flags = ["--rar-split"] if split else ["--hole-punch"] if profile == "stored-hole" else ["--adaptive"] if profile == "stored-adaptive" else ["--stream=64"]
    if split:
        for part in parts:
            if part != selected:
                flags += ["--rar-part", '"' + str(part.relative_to(root)) + '"']
    return {"phase": 27, "profile": profile, "parts": [str(p.relative_to(root)) for p in parts],
            "selected": str(selected.relative_to(root)), "sourceHashes": {str(p.relative_to(root)): hash_file(p) for p in parts},
            "expected": {p.name: hash_file(p) for p in inputs.iterdir()}, "flags": flags}


def compressed_tar_reference(root, profile):
    from compressed_tar import CODECS, fixture, digest

    _, codec, layout = profile.split("-")
    entries, raw, slices = fixture()
    chunks = (raw,) if layout == "single" else slices
    archive = root / f"sample.tar.{codec}"
    archive.write_bytes(b"".join(CODECS[codec](chunk) for chunk in chunks))
    return {"phase": 29, "profile": profile, "codec": codec, "layout": layout,
            "parts": [archive.name], "selected": archive.name,
            "sourceHashes": {archive.name: hash_file(archive)},
            "expected": {name: digest(data) for name, data in entries.items()},
            "flags": ["--hole-punch"]}


def single_compressed_reference(root, profile):
    from single_compressed import CODECS, fixture, sha

    _, codec, layout = profile.split("-")
    parts = fixture()
    decoded = parts[:1] if layout == "single" else parts
    archive = root / f"disk.img.{codec}"
    packed = [CODECS[codec](part) for part in decoded]
    payload = b"".join(decoded)
    archive.write_bytes(b"".join(packed))
    (root / "expected.img").write_bytes(payload)
    checkpoints = []
    source_end = output_end = 0
    for unit, part in zip(packed, decoded, strict=True):
        source_end += len(unit)
        output_end += len(part)
        checkpoints.append({"input": source_end, "output": output_end,
                            "prefixSha256": sha(payload[:output_end])})
    return {"phase": 30, "profile": profile, "codec": codec, "layout": layout,
            "parts": [archive.name], "selected": archive.name,
            "sourceHashes": {archive.name: hash_file(archive)},
            "expected": {"disk.img": sha(payload)}, "checkpoints": checkpoints,
            "flags": ["--hole-punch"]}


def extended_reference(root, profile):
    import hashlib
    import lzma
    from stage31_release import zip_xz
    from stage31_verify import ar

    rng = Random(31095)
    entries = {name: rng.randbytes(2 * 1024 * 1024 + 1) for name in ("first.bin", "second.bin")}
    archive = root / f"sample.{profile}"
    first = entries["first.bin"]
    if profile == "ar":
        archive.write_bytes(ar([(name + "/", data) for name, data in entries.items()]))
        first_end = 8 + 60 + len(first) + len(first) % 2
        final_end = 8
    else:
        zip64 = profile == "xz.zip64"
        zip_xz(archive, entries, zip64=zip64)
        first_end = 30 + len("first.bin") + len(lzma.compress(first, preset=1)) + (20 if zip64 else 0)
        final_end = 0
    original = archive.read_bytes()
    inputs = root / "inputs"
    inputs.mkdir()
    for name, data in entries.items():
        (inputs / name).write_bytes(data)
    return {"phase": 31, "profile": profile, "parts": [archive.name], "selected": archive.name,
            "sourceHashes": {archive.name: hash_file(archive)}, "expected": {name: hash_file(inputs / name) for name in entries},
            "cuts": [first_end, final_end], "prefixHashes": {str(end): hashlib.sha256(original[:end]).hexdigest()
                for end in (len(original), first_end, final_end)}, "flags": []}


def filesystem_reference(root, profile):
    import hashlib
    import zipfile

    rng = Random(32095)
    entries = {name: rng.randbytes(4 * 1024 * 1024 + 1)
               for name in ("first.bin", "second.bin")}
    archive = root / "sample.zip"
    # Force archive-level ZIP64 metadata as well as ZIP64 member headers.
    limit = zipfile.ZIP64_LIMIT
    try:
        if profile == "filesystem-zip64":
            zipfile.ZIP64_LIMIT = 1
        with zipfile.ZipFile(archive, "w") as writer:
            writer.writestr("first.bin", entries["first.bin"], compress_type=zipfile.ZIP_STORED)
            writer.writestr("second.bin", entries["second.bin"], compress_type=zipfile.ZIP_DEFLATED)
    finally:
        zipfile.ZIP64_LIMIT = limit
    with zipfile.ZipFile(archive) as reader:
        assert reader.testzip() is None
        first_end = reader.getinfo("second.bin").header_offset
    original = archive.read_bytes()
    assert (b"PK\x06\x06" in original[-150:]) == (profile == "filesystem-zip64")
    inputs = root / "inputs"
    inputs.mkdir()
    for name, data in entries.items():
        (inputs / name).write_bytes(data)
    return {"phase": 32, "profile": profile, "parts": [archive.name], "selected": archive.name,
            "sourceHashes": {archive.name: hash_file(archive)},
            "expected": {name: hash_file(inputs / name) for name in entries},
            "cuts": [first_end, 0], "prefixHashes": {str(end): hashlib.sha256(original[:end]).hexdigest()
                for end in (len(original), first_end, 0)}, "flags": []}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("phase", type=int, choices=range(23, 33))
    parser.add_argument("folder", type=Path)
    parser.add_argument("--profile", choices=(*RAR_PROFILES, *AES_PROFILES, *TAR_PROFILES, *SINGLE_PROFILES, *EXTENDED_PROFILES, "filesystem-zip", "filesystem-zip64"))
    args = parser.parse_args()
    args.folder.mkdir(parents=True, exist_ok=False)
    if args.phase == 32:
        if args.profile not in ("filesystem-zip", "filesystem-zip64"):
            parser.error("phase 32 requires a filesystem ZIP profile")
        manifest = filesystem_reference(args.folder, args.profile)
    elif args.phase == 31:
        if args.profile not in EXTENDED_PROFILES:
            parser.error("phase 31 requires an extended format profile")
        manifest = extended_reference(args.folder, args.profile)
    elif args.phase == 30:
        if args.profile not in SINGLE_PROFILES:
            parser.error("phase 30 requires a single compressed file profile")
        manifest = single_compressed_reference(args.folder, args.profile)
    elif args.phase == 29:
        if args.profile not in TAR_PROFILES:
            parser.error("phase 29 requires a compressed TAR profile")
        manifest = compressed_tar_reference(args.folder, args.profile)
    elif args.phase == 28:
        if args.profile not in AES_PROFILES:
            parser.error("phase 28 requires an AES ZIP profile")
        manifest = aes_reference(args.folder, args.profile)
    elif args.phase == 27:
        if args.profile is None:
            parser.error("phase 27 requires --profile")
        manifest = rar_reference(args.folder, args.profile)
    else:
        parts, expected, flags = make_reference(args.folder, args.phase)
        manifest = {"phase": args.phase, "parts": [part.name for part in parts],
                    "selected": parts[1 if len(parts) > 1 else 0].name,
                    "sourceHashes": source_hashes(parts), "expected": expected, "flags": flags}
    (args.folder / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
