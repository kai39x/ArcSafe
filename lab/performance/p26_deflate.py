"""P26: reproducible Deflate streams, separate traced plans and untraced pairs."""
import argparse
import json
from pathlib import Path
import random
import shutil
import tempfile
import zipfile

import p02_benchmark
from p02_benchmark import (KEEP_FREE, MIB, SEED, commands, file_record,
                           storage, write_payload, zip_fixture)
from p03_profile import generated_zip, invoke, load_report
from p20_space import run

ROOT = Path(__file__).resolve().parents[2]
WORK = ROOT / 'target/p26'
BUILDS = {'p24': ROOT / 'target/p24/p24.exe', 'trial': WORK / 'trial.exe'}
CASES = {'mixed16': ('mixed', 16), 'mixed64': ('mixed', 64),
         'random16': ('random', 16), 'random64': ('random', 64),
         'twelve16': ('twelve', 16), 'twelve': ('twelve', None),
         'safe': ('twelve', None), 'single': ('mixed', None)}


def fixture(folder, kind):
    if kind == 'twelve':
        (archive,), expected, _ = zip_fixture('deflate', folder)
        return archive, expected
    if kind == 'mixed':
        return generated_zip(folder, [('payload.bin', 96 * MIB)], zipfile.ZIP_DEFLATED)
    archive = folder / 'sample.zip'
    info = zipfile.ZipInfo('payload.bin')
    info.compress_type = zipfile.ZIP_DEFLATED
    with zipfile.ZipFile(archive, 'x') as bundle, bundle.open(info, 'w') as stream:
        expected = write_payload(stream, 96 * MIB, random.Random(SEED))
    return archive, {info.filename: expected}


def check():
    if storage(WORK) != dict(filesystem='NTFS', fixed=True) or shutil.disk_usage(WORK).free < 8192 * MIB:
        raise ValueError('Need fixed NTFS with 8 GiB headroom')


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('name')
    parser.add_argument('--cases', nargs='+', choices=CASES, default=list(CASES))
    builds = {**BUILDS, 'original': ROOT / 'lab/performance/baselines/p20/arcsafe.exe'}
    parser.add_argument('--build', nargs='+', choices=builds, default=['p24'])
    parser.add_argument('--pairs', type=int, default=0)
    parser.add_argument('--disk-probe', action='store_true', help='Separate 2 ms allocation check')
    args = parser.parse_args()
    if args.disk_probe:
        if not args.pairs:
            parser.error('Disk probe requires pairs')
        p02_benchmark.SAMPLE_SECONDS = 0.002
    unique = len(set(args.build)) == len(args.build)
    if not args.name.isidentifier() or not unique or (args.pairs and (args.pairs < 5 or len(args.build) < 2)):
        parser.error('Use a unique name and at least five pairs with distinct builds')
    WORK.mkdir(exist_ok=True)
    check()
    with (WORK / (args.name + '.jsonl')).open('x', encoding='utf-8') as out:
        def save(**data):
            print(json.dumps(data), file=out, flush=True)

        save(builds={k: file_record(builds[k]) for k in args.build}, sample=p02_benchmark.SAMPLE_SECONDS,
             disk=storage(WORK), seed=SEED)
        for case in args.cases:
            kind, batch = CASES[case]
            mode = 'safe' if case == 'safe' else 'max-space'
            with tempfile.TemporaryDirectory(dir=WORK) as temp:
                folder = Path(temp)
                archive, expected = fixture(folder, kind)
                record = file_record(archive)
                save(case=case, archive=record, expected=expected)
                for reserve in (None, KEEP_FREE):
                    plan, cmd = commands('arcsafe', mode, 'deflate', archive.name, reserve)
                    if batch:
                        for command in (plan, cmd):
                            command.append(f'--stream={batch}')
                    for pair in range(args.pairs or 1):
                        for key in (reversed(args.build) if pair % 2 else args.build):
                            check()
                            binary = builds[key]
                            data = dict(case=case, reserve=reserve, build=key, pair=pair, cmd=cmd)
                            if not args.pairs:
                                report = f'{key}-{reserve}.json'
                                elapsed, stdout, _ = invoke(binary, plan, folder, True, report)
                                if 'Refused:' in stdout or file_record(archive) != record:
                                    raise ValueError('Invalid standalone plan')
                                data.update(plan_seconds=elapsed, plan=load_report(folder / report))
                            row = run(binary, archive, record, expected, mode, cmd, not args.pairs)
                            save(**data, **row)
                            print(case, reserve, pair, key, round(row['seconds'], 4), flush=True)


if __name__ == '__main__':
    main()
