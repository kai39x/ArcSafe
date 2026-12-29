"""P21. Profile boundaries separately from alternating untraced CLI runs on fresh ZIPs."""
import argparse
import json
from pathlib import Path
import shutil
import tempfile
import zipfile

from p02_benchmark import (
    KEEP_FREE, MIB, SAMPLE_SECONDS, commands, file_record, storage, zip_fixture,
)
from p03_profile import generated_zip
from p20_space import run

CASES = {
    'target': ('small-files', 'max-space', None),
    'scale': ('4096', 'max-space', None),
    'reserve': ('small-files', 'max-space', KEEP_FREE),
    'stored': ('stored', 'max-space', None),
    'stored-reserve': ('stored', 'max-space', KEEP_FREE),
    'safe': ('stored', 'safe', None),
    'safe-reserve': ('stored', 'safe', KEEP_FREE),
    'deflate': ('deflate', 'max-space', None),
}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('output', type=Path)
    parser.add_argument('build', nargs='+', type=Path)
    parser.add_argument('--pairs', type=int, default=0)
    parser.add_argument('--cases', nargs='+', choices=CASES, default=CASES)
    args = parser.parse_args()
    if args.pairs < 0 or (args.pairs and len(args.build) < 2):
        parser.error('pair comparisons require multiple builds and a positive count')
    root = args.output.resolve().parent
    if storage(root) != dict(filesystem='NTFS', fixed=True):
        raise ValueError('Need fixed NTFS')
    builds = [p.resolve(strict=True) for p in args.build]
    with args.output.open('x', encoding='utf-8') as output:
        def save(**row):
            print(json.dumps(row), file=output, flush=True)

        save(builds=[file_record(b) for b in builds], interval=SAMPLE_SECONDS)
        for name in args.cases:
            case, mode, reserve = CASES[name]
            with tempfile.TemporaryDirectory(dir=root) as temp:
                folder = Path(temp)
                if case == '4096':
                    entries = [(f'group-{i // 64}/data-{i:04}.bin', 4096) for i in range(4096)]
                    archive, expected = generated_zip(folder, entries, zipfile.ZIP_STORED)
                else:
                    (archive,), expected, _ = zip_fixture(case, folder)
                record = file_record(archive)
                _, cmd = commands('arcsafe', mode, case, archive.name, reserve)
                save(case=name, archive=record, cmd=cmd, files=len(expected))
                for pair in range(args.pairs or 1):
                    order = list(enumerate(builds))
                    for index, binary in reversed(order) if pair % 2 else order:
                        if shutil.disk_usage(root).free < 4096 * MIB:
                            raise ValueError('Need 4 GiB free')
                        result = run(binary, archive, record, expected, mode, cmd, not args.pairs)
                        save(case=name, pair=pair, build=index, **result)
                        print(name, pair, index, round(result['seconds'], 4), flush=True)


if __name__ == '__main__':
    main()
