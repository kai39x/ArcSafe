"""Release CLI salvage checks using independently generated ZIP fixtures."""
import argparse
import hashlib
import io
import json
import struct
import subprocess
import tempfile
import zipfile
from pathlib import Path

ITEMS = {"first.txt": b"first intact", "middle.txt": b"middle intact", "last.txt": b"last intact"}
REPORT = ".arcsafe-salvage.json"


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def run(cli, *args, ok=True):
    proc = subprocess.run([str(cli), *map(str,args)], capture_output=True, encoding="utf-8", errors="replace")
    assert (proc.returncode == 0) == ok, proc.stdout+proc.stderr
    return json.loads(proc.stdout) if proc.stdout.strip() else None


class Stream(io.BytesIO):
    def seek(self, *args):
        raise OSError("non-seekable")


def fixture(path, profile):
    streaming = profile.startswith("stream")
    zip64 = profile.endswith("64")
    sink = Stream() if streaming else path.open("wb")
    try:
        with zipfile.ZipFile(sink,"w",compression=zipfile.ZIP_DEFLATED if streaming else zipfile.ZIP_STORED) as writer:
            for name,data in ITEMS.items():
                with writer.open(name,"w",force_zip64=zip64) as out:
                    out.write(data)
        if streaming:
            path.write_bytes(sink.getvalue())
    finally:
        sink.close()
    with zipfile.ZipFile(path) as archive:
        offsets=[]
        raw=path.read_bytes()
        for item in archive.infolist():
            n,x=struct.unpack_from("<HH",raw,item.header_offset+26)
            offsets.append((item.header_offset+30+n+x,item.compress_size))
    data=bytearray(path.read_bytes())
    if profile=="crc":
        data[offsets[1][0]]^=0xff
    elif profile=="local-header":
        data[0]^=1
    elif profile!="healthy":
        offset,size=offsets[-1]
        del data[offset+size//2:]
    path.write_bytes(data)


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("cli",type=Path)
    p.add_argument("evidence",type=Path)
    p.add_argument("--gui-fixture",type=Path)
    args=p.parse_args()
    cli=args.cli.resolve()
    results=[]
    with tempfile.TemporaryDirectory(prefix="ArcSafe-stage34-") as directory:
        root=Path(directory)
        for profile in ("healthy","crc","local-header","partial","partial64","stream","stream64"):
            case=root/profile
            case.mkdir()
            archive=case/"sample.zip.crdownload"
            fixture(archive,profile)
            before=sha(archive)
            scan=run(cli,"salvage",archive)
            expected=set(ITEMS)
            if profile=="crc": expected.remove("middle.txt")
            elif profile=="local-header": expected.remove("first.txt")
            elif profile!="healthy": expected.remove("last.txt")
            actual={row["path"] for row in scan["entries"] if row["state"]=="recoverable"}
            assert actual==expected,(profile,scan)
            output=case/"out"
            if profile!="healthy":
                declined=run(cli,"salvage",archive,"-o",output,ok=False)
                assert not output.exists() and declined["source_sha256"]==before
            report=run(cli,"salvage",archive,"-o",output,*(["--skip-damaged"] if profile!="healthy" else []))
            assert report["error"] is None
            assert report==json.loads((output/REPORT).read_text(encoding="utf-8"))
            assert {p.name for p in output.iterdir()}==expected|{REPORT}
            assert all((output/name).read_bytes()==ITEMS[name] for name in expected)
            assert sha(archive)==before==report["source_sha256"]
            results.append({"case":profile,"source_sha256_before":before,"source_sha256_after":sha(archive),
                            "recovered_sha256":{name:sha(output/name) for name in sorted(expected)},
                            "report":report,"consent_required":profile!="healthy"})
            print("PASS",profile,flush=True)
    args.evidence.parent.mkdir(parents=True,exist_ok=True)
    args.evidence.write_text(json.dumps({"cli_sha256":sha(cli),"cases":results},indent=2),encoding="utf-8")
    if args.gui_fixture:
        args.gui_fixture.parent.mkdir(parents=True,exist_ok=True)
        assert not args.gui_fixture.exists()
        fixture(args.gui_fixture,"crc")
        print("GUI fixture:",args.gui_fixture,"SHA256",sha(args.gui_fixture))


if __name__=="__main__":
    main()
