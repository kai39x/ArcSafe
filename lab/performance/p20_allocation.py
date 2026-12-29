"""Check NTFS allocation after each Safe write in two disposable source trees."""
import argparse
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import zipfile

from p02_benchmark import commands, file_record, storage, verify_output, zip_fixture
from p03_profile import environment, verified_status

BASE = 'bf5bedff96d2c277e72173c2dc655750b24407c9'
ENGINE = Path('crates/core/src/engine.rs')
MARK = 'temp.write_all(bytes)?;'


def build(root, name):
    tree = root / name
    bundle = root / (name + '.zip')
    subprocess.run(['git', 'archive', '--format=zip', '-o', bundle, BASE, 'Cargo.toml',
                    'Cargo.lock', 'crates'], check=True)
    with zipfile.ZipFile(bundle) as z:
        z.extractall(tree)
    if name == 'candidate':
        shutil.copyfile(ENGINE, tree / ENGINE)
    source = tree / ENGINE
    text = source.read_text(encoding='utf-8')
    if text.count(MARK) != 1:
        raise ValueError('Unexpected stage writer')
    digest = hashlib.sha256(text.encode()).hexdigest()
    probe = ('eprintln!("P20 ' + name + ' {} {} {}", entry.ordinal, '
             'staged_bytes + bytes.len() as u64, fsops::allocated_bytes(temp)?.unwrap());')
    source.write_text(text.replace(MARK, MARK + '\n                ' + probe), encoding='utf-8')
    target = root / 'build'
    subprocess.run(['cargo', '+stable', 'build', '--offline', '--locked', '--release',
                    '-p', 'arcsafe-cli', '--target-dir', target], cwd=tree, check=True)
    binary = root / (name + '.exe')
    shutil.copyfile(target / 'release/arcsafe.exe', binary)
    return binary, digest


def trial(folder, binary, name, case):
    (archive,), expected, _ = zip_fixture(case, folder)
    original = file_record(archive)
    _, args = commands('arcsafe', 'safe', case, archive.name)
    result = subprocess.run([binary, *args], cwd=folder, env=environment(False),
                            capture_output=True, timeout=120, check=True)
    verify_output(folder / 'out', expected)
    verified_status(binary, folder)
    if file_record(archive) != original:
        raise ValueError('Archive changed')
    prefix = b'P20 ' + name.encode() + b' '
    records = [tuple(map(int, line[len(prefix):].split()))
               for line in result.stderr.splitlines() if line.startswith(prefix)]
    if len(records) != {'stored': 512, 'deflate': 3276}[case]:
        raise ValueError('Incomplete probe')
    sizes = [item['bytes'] for item in expected.values()]
    peak = max(sum(sizes[:i]) + allocation for i, _, allocation in records)
    return dict(writes=len(records), peak_payload_bytes=peak, source=original,
                sequence=hashlib.sha256(json.dumps(records).encode()).hexdigest())


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('output', type=Path)
    parser.add_argument('--pairs', type=int, default=1, choices=range(1, 21))
    args = parser.parse_args()
    work = args.output.resolve().parent
    if storage(work) != dict(filesystem='NTFS', fixed=True) or shutil.disk_usage(work).free < 8 * 2**30:
        raise RuntimeError('Need fixed NTFS and 8 GiB free')
    with tempfile.TemporaryDirectory(dir=work) as scratch:
        root = Path(scratch)
        results = {}
        binaries = {}
        for name in ('base', 'candidate'):
            binary, digest = build(root, name)
            binaries[name] = binary
            results[name] = dict(engine_sha256_lf=digest, binary=file_record(binary), trials=[])
        for case in ('stored', 'deflate'):
            for index in range(args.pairs):
                for name in (reversed(binaries) if index % 2 else binaries):
                    with tempfile.TemporaryDirectory(dir=root) as tmp:
                        row = trial(Path(tmp), binaries[name], name, case)
                        results[name]['trials'].append(dict(case=case, pair=index, **row))
                        print(case, index, name, row['peak_payload_bytes'], flush=True)
        with args.output.open('x', encoding='utf-8') as out:
            json.dump(results, out, indent=2)


if __name__ == '__main__':
    main()
