"""P25. Measure one generated ZIP member at a time, only on fresh NTFS copies."""
import argparse
import json
from pathlib import Path
import shutil
import tempfile
import zipfile

from p02_benchmark import KEEP_FREE, MIB, SAMPLE_SECONDS, commands, file_record, storage
from p03_profile import generated_zip
from p20_space import run

ROOT = Path(__file__).resolve().parents[2]
WORK = ROOT / 'target/p25'
BUILDS = {
    'original': ROOT / 'lab/performance/baselines/p20/arcsafe.exe',
    'p20': ROOT / 'target/p20/candidate.exe',
    'p24': ROOT / 'target/p24/p24.exe',
    'trial': WORK / 'trial.exe',
}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('name')
    parser.add_argument('--build', nargs='+', choices=BUILDS, default=['p24'])
    parser.add_argument('--sizes', nargs='+', type=int, choices=[96, 1024, 10240], default=[96])
    parser.add_argument('--cases', nargs='+', default=['default', 'reserve'],
                        choices=['default', 'reserve', 'p07', 'safe', 'safe-reserve', 'deflate'])
    parser.add_argument('--pairs', type=int, default=0)
    args = parser.parse_args()
    if not args.name.isidentifier() or args.pairs < 0 or (args.pairs and len(args.build) < 2):
        parser.error('Invalid name or paired run')
    disk = storage(WORK)
    if disk != dict(filesystem='NTFS', fixed=True):
        raise ValueError('Need fixed NTFS')

    def check_free(size):
        free = shutil.disk_usage(WORK).free
        if free < (4 * size + 8192) * MIB:
            raise ValueError('Insufficient laboratory headroom')
        return free

    with (WORK / (args.name + '.jsonl')).open('x', encoding='utf-8') as out:
        def save(**data):
            print(json.dumps(data), file=out, flush=True)

        save(disk=disk, sample=SAMPLE_SECONDS, free=check_free(max(args.sizes)),
             builds={key: file_record(BUILDS[key]) for key in args.build})
        for size in args.sizes:
            for compressed in (False, True):
                cases = [c for c in args.cases if (c == 'deflate') == compressed]
                if not cases:
                    continue
                check_free(size)
                with tempfile.TemporaryDirectory(dir=WORK) as temp:
                    method = zipfile.ZIP_DEFLATED if compressed else zipfile.ZIP_STORED
                    archive, expected = generated_zip(Path(temp), [('payload.bin', size * MIB)], method)
                    record = file_record(archive)
                    for case in cases:
                        mode = 'safe' if case.startswith('safe') else 'max-space'
                        reserve = KEEP_FREE if case.endswith('reserve') or case == 'p07' else None
                        _, cmd = commands('arcsafe', mode, 'stored', archive.name, reserve)
                        if case in ('p07', 'deflate'):
                            cmd.append('--stream=16')
                        save(size=size, case=case, archive=record, expected=expected, cmd=cmd)
                        for pair in range(args.pairs or 1):
                            order = reversed(args.build) if pair % 2 else args.build
                            for key in order:
                                check_free(size)
                                row = run(BUILDS[key], archive, record, expected, mode, cmd, not args.pairs)
                                save(size=size, case=case, pair=pair, build=key, **row)
                                print(size, case, pair, key, round(row['seconds'], 4), flush=True)


if __name__ == '__main__':
    main()
