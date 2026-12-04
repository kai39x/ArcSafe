"""Host-side references and cold-boot checks. Python standard library only."""

import argparse
import hashlib
import json
import struct
from pathlib import Path
import zipfile


POINTS = ("Published", "BeforeTruncate", "Truncated", "CutSynced", "CutRecorded")
DISK_KINDS = ("disk-zip", "disk-zip64")
SPLIT_POINTS = ("Published", "BeforeTruncate", "PartTruncated", "PartSynced", "CutSynced", "CutRecorded")


def sha(data):
    return hashlib.sha256(data).hexdigest()


def prepare(directory, kind):
    directory.mkdir()
    disks = kind in DISK_KINDS
    archive = directory / ("reference.zip" if disks else "source.zip")
    wide = kind in ("zip64", "split-zip64", "disk-zip64")
    limit = zipfile.ZIP64_LIMIT
    try:
        if wide:
            zipfile.ZIP64_LIMIT = 1024
        with zipfile.ZipFile(archive, "x") as z:
            for name, method in [("a.bin", zipfile.ZIP_STORED), ("sub/b.bin", zipfile.ZIP_DEFLATED)]:
                payload = hashlib.shake_256(name.encode()).digest(2 * 1024**2)
                z.writestr(zipfile.ZipInfo(name), payload, compress_type=method)
    finally:
        zipfile.ZIP64_LIMIT = limit
    data = archive.read_bytes()
    if (data[-42:-38] == b"PK\x06\x07") != wide:
        raise ValueError("Unexpected ZIP64 end records")
    volume = 1536 * 1024
    with zipfile.ZipFile(archive) as z:
        members = sorted(z.infolist(), key=lambda i: -i.header_offset)
        indexes = [{"path": m.filename, "sha256": sha(z.read(m))} for m in members]
        if disks:
            data = pkware_disks(data, z.start_dir, len(members), volume, wide)
        marker = 4 if disks else 0
        cuts = [m.header_offset + marker for m in members]
        if disks:
            # ArcSafe includes the recognized split signature in the final cut.
            cuts[-1] = 0
        ends = [len(data), *cuts]
        manifest = {
            "kind": kind,
            "prefixes": [{"length": n, "sha256": sha(data[:n])} for n in ends],
            "members": indexes,
        }
    if disks or kind.startswith("split-"):
        cut = manifest["prefixes"][1]["length"]
        starts = list(range(0, len(data), volume))
        parts = list(zip(starts, [*starts[1:], len(data)]))
        if len(parts) != 3 or not starts[1] < cut < starts[2]:
            raise ValueError("Fixture must span three parts and cut inside part 2")
        names = ("source.z01", "source.z02", "source.zip") if disks else [
            f"source.zip.{i:03d}" for i in range(1, len(parts) + 1)
        ]
        for name, (start, end) in zip(names, parts):
            (directory / name).write_bytes(data[start:end])
        manifest["clusterBytes"] = 4096
        manifest["afterFirstPart"] = starts[-1]
        lengths = {p["length"] for p in manifest["prefixes"]} | set(starts)
        manifest["partStates"] = {n: {
            name: {"length": len(payload), "sha256": sha(payload)}
            for name, (start, end) in zip(names, parts)
            for payload in [data[start:max(start, min(n, end))]]
        } for n in sorted(lengths)}
    (directory / "manifest.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")


def pkware_disks(raw, central, count, volume, wide):
    # Keep physical payload coordinates and use disk-relative central offsets.
    # ZIP64 deliberately exercises the 64-bit offset and disk-number extra fields.
    data = bytearray(b"PK\x07\x08" + raw[:central])
    cursor = central
    start = len(data)
    for _ in range(count):
        header = bytearray(raw[cursor:cursor + 46])
        if header[:4] != b"PK\x01\x02":
            raise ValueError("Missing fixture central header")
        name_len, extra_len, comment_len = struct.unpack_from("<3H", header, 28)
        name_at = cursor + 46
        extra_at = name_at + name_len
        comment_at = extra_at + extra_len
        cursor = comment_at + comment_len
        name = raw[name_at:extra_at]
        extra = raw[extra_at:comment_at]
        position = struct.unpack_from("<I", header, 42)[0]
        if wide:
            tag, length = struct.unpack_from("<HH", extra)
            if tag != 1 or len(extra) != length + 4:
                raise ValueError("Unexpected fixture ZIP64 extra fields")
            size_len = 8 * sum(n == 0xffffffff for n in struct.unpack_from("<2I", header, 20))
            if position == 0xffffffff:
                position = struct.unpack_from("<Q", extra, 4 + size_len)[0]
        disk, relative = divmod(position + 4, volume)
        if wide:
            payload = extra[4:4 + size_len] + struct.pack("<QI", relative, disk)
            extra = struct.pack("<HH", 1, len(payload)) + payload
            struct.pack_into("<H", header, 30, len(extra))
            struct.pack_into("<H", header, 34, 0xffff)
            struct.pack_into("<I", header, 42, 0xffffffff)
        else:
            struct.pack_into("<H", header, 34, disk)
            struct.pack_into("<I", header, 42, relative)
        data.extend(header + name + extra + raw[comment_at:cursor])
    end = len(data)
    disk, relative = divmod(start, volume)
    if end // volume != disk:
        raise ValueError("Fixture central directory crosses disks")
    if wide:
        data.extend(struct.pack("<4sQHHIIQQQQ", b"PK\x06\x06", 44, 45, 45,
                                disk, disk, count, count, end - start, relative))
        data.extend(struct.pack("<4sIQI", b"PK\x06\x07", disk, end % volume, disk + 1))
        count, size, relative = 0xffff, 0xffffffff, 0xffffffff
    else:
        size = end - start
    data.extend(struct.pack("<4s4H2IH", b"PK\x05\x06", disk, disk, count, count, size, relative, 0))
    if (len(data) - 1) // volume != disk:
        raise ValueError("Fixture ZIP end records cross disks")
    return data


def verify(manifest, evidence, cut, point):
    prefixes = manifest["prefixes"]
    members = manifest["members"]
    done = point == "Finished"
    points = SPLIT_POINTS if "partStates" in manifest else POINTS
    if not done and (point not in points or not 1 <= cut <= len(members)):
        raise ValueError("Unknown cut or checkpoint")
    completed = len(members) if done else cut if point == "CutRecorded" else cut - 1
    pending = None if done or point == "CutRecorded" else "Published"
    expected_state = (completed, pending, None if pending is None else cut - 1,
                      prefixes[completed]["length"], done)
    state = evidence["state"]
    actual_state = tuple(state[k] for k in ("completed", "pending", "index", "recordedLength", "done"))
    if actual_state != expected_state:
        raise ValueError(f"Journal checkpoint {actual_state} differs from {expected_state}")
    if "partStates" in manifest:
        old, end, after_part = split_lengths(manifest, cut)
        lengths = ([prefixes[-1]["length"]] if done else
                   [old, after_part] if point == "PartTruncated" else
                   [after_part] if point == "PartSynced" else
                   [old] if point in ("Published", "BeforeTruncate") else [end])
        survived = next((n for n in lengths if evidence["parts"] == manifest["partStates"][str(n)]), None)
        if survived is None:
            raise ValueError("Surviving ZIP parts do not match the expected lengths and SHA-256")
        if "clusterBytes" in manifest:
            allocated = allocation(manifest, survived)
            observed = evidence["storage"]
            per_part = {name: p["allocated"] for name, p in observed["parts"].items()}
            # The unsynced EOF update can survive while its old clusters remain allocated.
            if per_part != allocated and not (
                point == "PartTruncated" and per_part == allocation(manifest, old)
            ):
                raise ValueError("Cold NTFS allocation differs from the surviving cut")
            check_sample(observed, manifest["partStates"][str(survived)], per_part)
    else:
        if done:
            allowed = [prefixes[-1]]
        elif point == "Truncated":
            allowed = prefixes[cut - 1:cut + 1]
        else:
            allowed = [prefixes[cut - 1 if point in ("Published", "BeforeTruncate") else cut]]
        if evidence["archive"] not in allowed:
            raise ValueError("Surviving archive length or SHA-256 differs from reference")
    expected_files = {m["path"]: m["sha256"] for m in members[:len(members) if done else cut]}
    if evidence["files"] != expected_files:
        raise ValueError("Published names or SHA-256 digests differ from reference")


def split_lengths(manifest, cut):
    prefixes = manifest["prefixes"]
    old, end = (p["length"] for p in prefixes[cut - 1:cut + 1])
    after_part = max((int(n) for n in manifest["partStates"] if end < int(n) < old), default=end)
    return old, end, after_part


def allocation(manifest, length):
    unit = manifest["clusterBytes"]
    return {name: ((part["length"] + unit - 1) // unit) * unit
            for name, part in manifest["partStates"][str(length)].items()}


def check_sample(sample, part_state, per_part):
    if ({name: p["length"] for name, p in sample["parts"].items()} !=
            {name: p["length"] for name, p in part_state.items()}):
        raise ValueError("Measured part lengths differ from the fixture")
    if {name: p["allocated"] for name, p in sample["parts"].items()} != per_part:
        raise ValueError("Measured per-part allocation differs from the fixture")
    if sample["allocated"] != sum(per_part.values()) or sample["length"] != sum(
            part["length"] for part in part_state.values()):
        raise ValueError("Measured totals differ from their per-part values")


def verify_space(manifest, evidence, cut):
    old, end, after_part = split_lengths(manifest, cut)
    # At PartTruncated only the first affected EOF has changed, and trim has not run.
    for sample, length in (("before", old), ("after", end)):
        check_sample(evidence[sample], manifest["partStates"][str(length)], allocation(manifest, length))
    eof_sample = evidence["afterEof"]
    per_part = {name: p["allocated"] for name, p in eof_sample["parts"].items()}
    if per_part not in (allocation(manifest, old), allocation(manifest, after_part)):
        raise ValueError("Allocation after the first EOF change differs from the fixture")
    check_sample(eof_sample, manifest["partStates"][str(after_part)], per_part)
    before, after = evidence["before"], evidence["after"]
    released = before["allocated"] - after["allocated"]
    if released <= 0 or not (released == evidence["allocatedReleased"] ==
                            after["free"] - before["free"] == evidence["volumeFreeDelta"]):
        raise ValueError("NTFS allocation and free-space deltas do not match")
    if evidence["logicalReleased"] != old - end:
        raise ValueError("Logical release differs from the planned cut")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("action", choices=["prepare", "verify", "verify-space"])
    parser.add_argument("directory", type=Path)
    parser.add_argument("--kind", choices=["zip", "zip64", "split-zip", "split-zip64", *DISK_KINDS])
    parser.add_argument("--evidence", type=Path)
    parser.add_argument("--cut", type=int)
    parser.add_argument("--point", choices=[*dict.fromkeys(POINTS + SPLIT_POINTS), "Finished"])
    args = parser.parse_args()
    if args.action == "prepare":
        prepare(args.directory, args.kind)
    else:
        manifest = json.loads((args.directory / "manifest.json").read_text(encoding="utf-8-sig"))
        evidence = json.loads(args.evidence.read_text(encoding="utf-8-sig"))
        if args.action == "verify-space":
            verify_space(manifest, evidence, args.cut)
        else:
            verify(manifest, evidence, args.cut, args.point)
