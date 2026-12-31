"""Paired, release-only P31 trials. Every extraction uses a new verified copy."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import random
import shutil
import tempfile
import zipfile

import p02_benchmark as p

ROOT = Path('target/p31').resolve()
HASHES = {
    'p30': '49e9f8213227255d895aae0643e085907146fe167e9572b0475f52908798e0be',
    'pre20': '9111a52f5cf4cfd22f9f5ca135aef7b63d250003636e4106e127c39978cc9d71',
    'hatchzip': '65c14ae0aa00d754a4e506269dd852894581a701b4b08b5dce5dfcefb08c3850',
}
GROUPS = {'zip': ('stored', 'deflate', 'mixed', 'text'),
          'packed': ('solid-7z', 'split-rar'), 'small': ('small-files',),
          'large': (p.LARGE_CASE,)}
MODES = ('safe', 'max-space')
POLICIES = (None, p.KEEP_FREE)


def require(condition, detail):
    if not condition:
        raise ValueError(detail)


def builds():
    bins = {'p30': Path('target/p30/arcsafe.exe').resolve(),
            'pre20': Path('lab/performance/baselines/p20/arcsafe.exe').resolve(),
            'hatchzip': Path(shutil.which('hatchzip.exe')).resolve()}
    for key, path in bins.items():
        require(p.hash_file(path).lower() == HASHES[key], f'Wrong binary {key}')
    return bins


def fixture(case, folder):
    if case in GROUPS['packed']:
        tool = '7-Zip/7z.exe' if case == 'solid-7z' else 'WinRAR/Rar.exe'
        return p.packed_fixture(case, folder, Path(os.environ['ProgramFiles']) / tool)
    if case not in ('mixed', 'text'):
        return p.zip_fixture(case, folder)
    archive = folder / 'sample.zip'
    rng = random.Random(3131)
    expected = {}
    with zipfile.ZipFile(archive, 'x') as bundle:
        if case == 'mixed':
            for i, size in enumerate([0, 1, 4095, 4097, 65537, 3*p.MIB, 9*p.MIB]):
                name = f'بيانات/part-{i}.bin'
                info = zipfile.ZipInfo(name)
                info.compress_type = zipfile.ZIP_DEFLATED if i % 2 else zipfile.ZIP_STORED
                with bundle.open(info, 'w') as stream:
                    expected[name] = p.write_payload(stream, size, rng, bool(i % 2))
        else:
            data = b'log entry: cached object 1245.\r\n' * 524288
            info = zipfile.ZipInfo('events.log')
            bundle.writestr(info, data, compress_type=zipfile.ZIP_DEFLATED)
            expected[info.filename] = dict(bytes=len(data), sha256=hashlib.sha256(data).hexdigest())
    return [archive], expected, []


def order(index):
    # Each adjacent pair reverses the order. Rotate the middle position.
    seq = (('p30', 'pre20', 'hatchzip'), ('pre20', 'hatchzip', 'p30'),
           ('hatchzip', 'p30', 'pre20'))[(index // 2) % 3]
    return seq[::-1] if index % 2 else seq


def engine(key):
    return 'hatchzip' if key == 'hatchzip' else 'arcsafe'


def run(group, suffix, pilot):
    root = ROOT
    bins = builds()
    os.environ.pop('ARCSAFE_TIMINGS', None)
    os.environ.pop('HATCHZIP_PASSWORD', None)
    require(p.storage(root) == dict(filesystem='NTFS', fixed=True), 'Need fixed local NTFS')
    floor = (35 if group == 'large' else 8) * 1024**3
    require(shutil.disk_usage(root).free >= floor, 'Insufficient headroom')
    rounds = 1 if pilot else 2 if group == 'large' else 10
    require(not (pilot and group == 'large'), 'No extra large rounds')
    with (root / f'{group}{suffix}.jsonl').open('x', encoding='utf8') as out:
        def emit(**row):
            print(json.dumps(row, ensure_ascii=True), file=out, flush=True)

        with tempfile.TemporaryDirectory(dir=root) as temp:
            emit(hashes=HASHES, windows=platform.version(), python=platform.python_version(),
                 rounds=rounds, negative=p.verify_negative_tests(Path(temp)))
        for case in GROUPS[group]:
            with tempfile.TemporaryDirectory(dir=root) as temp:
                parts, expected, pack = fixture(case, Path(temp))
                source = {part.name: p.file_record(part) for part in parts}
                emit(case=case, source=source, expected=expected, pack=pack)
                for mode in MODES:
                    for reserve in POLICIES:
                        for index in range(rounds):
                            for key in order(index):
                                require(shutil.disk_usage(root).free >= floor - (10*1024**3
                                        if group == 'large' else 0), 'Headroom changed')
                                row = p.run_trial(bins[key], engine(key), mode, case, parts,
                                                  source, expected, root, reserve)
                                samples = row.pop('samples', [])
                                row.update(sampleCount=len(samples),
                                           missed=sum(s[2] is None for s in samples))
                                emit(case=case, modeName=mode, reserve=reserve, pair=index+1,
                                     build=key, **row)
                                require(row['status'] == 'ok' and row['peakWorkingSetBytes']
                                        and samples[-1][2] is not None, (case, key, row))
                            print(case, mode, reserve, index+1, flush=True)
                require(source == {part.name: p.file_record(part) for part in parts}, 'Master changed')
    require(bins == builds(), 'Binary changed')


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('groups', choices=GROUPS, nargs='+')
    parser.add_argument('--suffix', default='')
    parser.add_argument('--pilot', action='store_true')
    args = parser.parse_args()
    require(not args.suffix or args.suffix.isalnum(), 'Invalid suffix')
    for group in args.groups:
        run(group, args.suffix, args.pilot)
