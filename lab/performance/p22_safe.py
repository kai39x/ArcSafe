"""P22. Isolated Safe extraction on local NTFS, timed or separately profiled."""
import argparse
import json
from pathlib import Path
import shutil
import tempfile
import zipfile

from p02_benchmark import (
    KEEP_FREE, MIB, SAMPLE_SECONDS, commands, file_record, measure, storage,
    verify_output, work_allocation,
)
from p03_profile import environment, generated_zip, load_report, verified_status


def fixture(root, count, deep):
    entries = []
    for i in range(count):
        prefix = f'a/b/c/d/e/f/g/{i // 64}/' if deep else ''
        entries.append((f'{prefix}data-{i:04}.bin', 4096))
    return generated_zip(root, entries, zipfile.ZIP_STORED)


def run(binary, archive, record, expected, cmd, existing, profile):
    with tempfile.TemporaryDirectory(dir=archive.parent) as scratch:
        folder = Path(scratch)
        source = folder / archive.name
        shutil.copyfile(archive, source)
        if file_record(source) != record:
            raise ValueError('Copy mismatch')
        out = folder / 'out'
        if existing:
            for name in expected:
                (out / name).parent.mkdir(exist_ok=True, parents=True)
            marker = out / 'keep.txt'
            marker.write_bytes(b'keep me')
            expected = dict(expected, **{marker.name: file_record(marker)})
        result = measure([binary, *cmd], folder, work_allocation(folder), environment(profile))
        log = result.pop('log')
        if result['returncode'] or result['peakWorkingSetBytes'] is None:
            raise RuntimeError(log.replace(str(folder), '<trial>'))
        state = verified_status(binary, folder)
        if state.get('recordedAllocatedRelease', 0) or source.read_bytes() != archive.read_bytes():
            raise ValueError('Source changed')
        verify_output(out, expected)
        if profile:
            result['profile'] = load_report(folder / 'timings.json')
        result['verified'] = len(expected)
        result['samples'] = len(result['samples'])
        return result


def main():
    p = argparse.ArgumentParser()
    p.add_argument('output', type=Path)
    p.add_argument('base', type=Path)
    p.add_argument('candidate', type=Path, nargs='?')
    p.add_argument('--pairs', type=int, default=0)
    p.add_argument('--cases', nargs='+', default=['flat', 'deep', 'flat-old', 'deep-old'])
    p.add_argument('--sizes', nargs='+', type=int, default=[512, 4096])
    p.add_argument('--reserve', choices=['both', 'default', 'fixed'], default='both')
    args = p.parse_args()
    if bool(args.candidate) != bool(args.pairs) or args.pairs < 0:
        p.error('Use one executable for traces or two with --pairs for timing')
    folder = args.output.resolve().parent
    disk = storage(folder)
    if disk != dict(filesystem='NTFS', fixed=True) or shutil.disk_usage(folder).free < 4096 * MIB:
        raise RuntimeError('Need local NTFS with 4 GiB headroom')
    binaries = {'base': args.base.resolve()}
    if args.candidate:
        binaries['candidate'] = args.candidate.resolve()
    reserves = {'both': [None, KEEP_FREE], 'default': [None], 'fixed': [KEEP_FREE]}
    with args.output.open('x', encoding='utf8') as out:
        def save(row):
            print(json.dumps(row), file=out, flush=True)

        save(dict(disk=disk, sample_seconds=SAMPLE_SECONDS,
                  builds={k: file_record(v) for k, v in binaries.items()}))
        for count in args.sizes:
            for case in args.cases:
                if case not in ('flat', 'deep', 'flat-old', 'deep-old', 'smart'):
                    p.error('Unknown case')
                existing = case.endswith('-old')
                mode = 'smart' if case == 'smart' else 'safe'
                with tempfile.TemporaryDirectory(dir=folder) as scratch:
                    archive, expected = fixture(Path(scratch), count, case.startswith('deep'))
                    record = file_record(archive)
                    for reserve in reserves[args.reserve]:
                        _, cmd = commands('arcsafe', mode, case, archive.name, reserve)
                        if existing:
                            cmd.append('--skip-existing')
                        for pair in range(args.pairs or 1):
                            for key in (reversed(binaries) if pair % 2 else binaries):
                                result = run(binaries[key], archive, record, expected, cmd,
                                             existing, not args.pairs)
                                save(dict(case=case, files=count, archive=record, reserve=reserve,
                                          cmd=cmd, pair=pair, build=key, **result))
                                print(count, case, reserve, pair, key, round(result['seconds'], 3),
                                      flush=True)


if __name__ == '__main__':
    main()
