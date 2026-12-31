"""Build a local source-only P18 test archive from the reviewed input list."""
from pathlib import Path
import gzip
import hashlib
import io
import json
import tarfile

evidence = Path("docs/arcsafe-progress/evidence")
previous = json.loads((evidence / "P17/review.json").read_bytes())
current = json.loads((evidence / "P18/review.json").read_bytes())["current"]
inputs = {**previous["source"], **{p: h for p, h in current.items() if p.startswith("crates/")}}
files = {}
for name, digest in inputs.items():
    data = Path(name).read_bytes()
    if hashlib.sha256(data).hexdigest() != digest:
        raise ValueError(f"Updated source needs review: {name}")
    files[name] = data
for name in ("LICENSE-APACHE", "LICENSE-MIT", "docs/MACOS.ar.md", ".github/scripts/macos_smoke.py"):
    files[name] = Path(name).read_bytes()
files["SHA256SUMS"] = "".join(
    f"{hashlib.sha256(data).hexdigest()}  {name}\n" for name, data in sorted(files.items())
).encode()
base = "ArcSafe-P18-source"
archive = Path("target/p18") / (base + ".tar.gz")
archive.parent.mkdir(parents=True, exist_ok=True)
with archive.open("xb") as raw, gzip.GzipFile(filename="", fileobj=raw, mode="wb", mtime=0) as zipped:
    with tarfile.open(fileobj=zipped, mode="w|") as package:
        for name, data in sorted(files.items()):
            member = tarfile.TarInfo(base + "/" + name)
            member.size = len(data)
            package.addfile(member, io.BytesIO(data))
with tarfile.open(archive) as package:
    if package.getnames() != [base + "/" + name for name in sorted(files)]:
        raise ValueError("Unexpected archive contents")
    for member in package:
        if not member.isfile() or package.extractfile(member).read() != files[member.name.split("/", 1)[1]]:
            raise ValueError(member.name)
print(hashlib.sha256(archive.read_bytes()).hexdigest(), archive.name, sep="  ")
