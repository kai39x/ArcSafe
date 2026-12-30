"""P27: profile independent batches and time alternating untraced builds."""
import argparse
import json
from pathlib import Path
import random
import shutil
import subprocess
import tempfile
import zipfile

from p02_benchmark import (KEEP_FREE, MIB, SAMPLE_SECONDS, SEED, commands, file_record,
                           storage, write_payload, zip_fixture)
from p03_profile import generated_zip
from p20_space import run

ROOT = Path(__file__).resolve().parents[2]
WORK = ROOT / 'target/p27'
BUILDS = {'p24': ROOT / 'target/p24/p24.exe', 'trial': WORK / 'trial.exe',
          'original': ROOT / 'lab/performance/baselines/p20/arcsafe.exe'}
CASES = ('medium', 'mixed', 'seven')


def fixture(folder, case):
    if case == 'medium':
        (archive,), expected, _ = zip_fixture('deflate', folder)
        return archive, expected
    if case == 'mixed':
        sizes = [1, 2, 1, 6] * 3 + [18]
        return generated_zip(folder, [(f'{n:02}.bin', size * MIB)
                                      for n, size in enumerate(sizes)], zipfile.ZIP_DEFLATED)
    rng = random.Random(SEED)
    expected = {}
    for n in range(5):
        name = f'{n}.bin'
        with (folder / name).open('xb') as stream:
            expected[name] = write_payload(stream, 2 * MIB, rng, True)
    archive = folder / 'blocks.7z'
    subprocess.run([r'C:\Program Files\7-Zip\7z.exe', 'a', '-t7z', '-ms=off',
                    '-m0=lzma2:d=1m', '-mtm=off', '-mmt=1', archive.name, *expected],
                   cwd=folder, check=True, stdout=subprocess.DEVNULL)
    return archive, expected


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('name')
    parser.add_argument('--cases', nargs='+', choices=CASES, default=CASES)
    parser.add_argument('--build', nargs='+', choices=BUILDS, default=['p24'])
    parser.add_argument('--workers', nargs='+', type=int, choices=(0, 1, 2, 4), default=[1, 2, 4])
    parser.add_argument('--mode', nargs='+', choices=('safe', 'max-space'), default=['safe'])
    parser.add_argument('--pairs', type=int, default=0)
    args = parser.parse_args()
    if not args.name.isidentifier() or len(set(args.build)) != len(args.build):
        parser.error('Use a new file stem and distinct builds')
    if args.pairs and (args.pairs < 5 or len(args.build) < 2):
        parser.error('Need at least five pairs and two builds')
    WORK.mkdir(exist_ok=True)
    if storage(WORK) != dict(filesystem='NTFS', fixed=True):
        raise ValueError('Expected local fixed NTFS')
    with (WORK / (args.name + '.jsonl')).open('x', encoding='utf-8') as out:
        def save(**row):
            print(json.dumps(row), file=out, flush=True)

        save(builds={k: file_record(BUILDS[k]) for k in args.build},
             sample=SAMPLE_SECONDS, disk=storage(WORK), seed=SEED)
        for case in args.cases:
            with tempfile.TemporaryDirectory(dir=WORK) as temp:
                archive, expected = fixture(Path(temp), case)
                record = file_record(archive)
                save(case=case, archive=record, expected=expected)
                for mode in args.mode:
                    for reserve in (None, KEEP_FREE):
                        for workers in args.workers:
                            _, cmd = commands('arcsafe', mode, case, archive.name, None)
                            if reserve:
                                cmd.extend(['--keep-free', str(reserve)])
                            if workers:
                                cmd.extend(['--workers', str(workers)])
                            for pair in range(args.pairs or 1):
                                for key in (reversed(args.build) if pair % 2 else args.build):
                                    if shutil.disk_usage(WORK).free < 8192 * MIB:
                                        raise ValueError('Need 8 GiB headroom')
                                    data = run(BUILDS[key], archive, record, expected, mode, cmd,
                                               not args.pairs)
                                    save(case=case, mode=mode, reserve=reserve, workers=workers,
                                         cmd=cmd, pair=pair, build=key, **data)
                                    if not args.pairs:
                                        p = data['profile']
                                        print(case, mode, reserve, workers, round(data['seconds'], 4),
                                              p['batch_widths'], {s: round(v['elapsed_ns']/1e6, 2)
                                              for s, v in p['stages'].items()
                                              if s.startswith('parallel')}, flush=True)


if __name__ == '__main__':
    main()
