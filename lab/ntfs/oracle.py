"""Host-side references and cold-boot checks. Python standard library only."""

import argparse
import hashlib
import json
from pathlib import Path
import zipfile


POINTS = ("Published", "BeforeTruncate", "Truncated", "CutSynced", "CutRecorded")


def sha(data):
    return hashlib.sha256(data).hexdigest()


def prepare(directory, kind):
    directory.mkdir()
    archive = directory / "source.zip"
    limit = zipfile.ZIP64_LIMIT
    try:
        if kind == "zip64":
            zipfile.ZIP64_LIMIT = 1024
        with zipfile.ZipFile(archive, "x") as z:
            for name, method in [("a.bin", zipfile.ZIP_STORED), ("sub/b.bin", zipfile.ZIP_DEFLATED)]:
                payload = hashlib.shake_256(name.encode()).digest(2 * 1024**2)
                z.writestr(zipfile.ZipInfo(name), payload, compress_type=method)
    finally:
        zipfile.ZIP64_LIMIT = limit
    data = archive.read_bytes()
    with zipfile.ZipFile(archive) as z:
        members = sorted(z.infolist(), key=lambda i: -i.header_offset)
        ends = [len(data)] + [m.header_offset for m in members]
        manifest = {
            "kind": kind,
            "prefixes": [{"length": n, "sha256": sha(data[:n])} for n in ends],
            "members": [{"path": m.filename, "sha256": sha(z.read(m))} for m in members],
        }
    # In a generated two-member archive the ZIP64 locator immediately precedes EOCD.
    if (data[-42:-38] == b"PK\x06\x07") != (kind == "zip64"):
        raise ValueError("Unexpected ZIP64 end records")
    (directory / "manifest.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")


def verify(manifest, evidence, cut, point):
    prefixes = manifest["prefixes"]
    members = manifest["members"]
    done = point == "Finished"
    if not done and (point not in POINTS or not 1 <= cut <= len(members)):
        raise ValueError("Unknown cut or checkpoint")
    completed = len(members) if done else cut if point == "CutRecorded" else cut - 1
    pending = None if done or point == "CutRecorded" else "Published"
    expected_state = (completed, pending, None if pending is None else cut - 1,
                      prefixes[completed]["length"], done)
    state = evidence["state"]
    actual_state = tuple(state[k] for k in ("completed", "pending", "index", "recordedLength", "done"))
    if actual_state != expected_state:
        raise ValueError(f"Journal checkpoint {actual_state} differs from {expected_state}")
    # Before the source flush returns, either the old or new length can survive.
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


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("action", choices=["prepare", "verify"])
    parser.add_argument("directory", type=Path)
    parser.add_argument("--kind", choices=["zip", "zip64"])
    parser.add_argument("--evidence", type=Path)
    parser.add_argument("--cut", type=int)
    parser.add_argument("--point", choices=[*POINTS, "Finished"])
    args = parser.parse_args()
    if args.action == "prepare":
        prepare(args.directory, args.kind)
    else:
        verify(json.loads((args.directory / "manifest.json").read_text(encoding="utf-8-sig")),
               json.loads(args.evidence.read_text(encoding="utf-8-sig")), args.cut, args.point)
