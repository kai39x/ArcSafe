"""P20 Release comparison. Use generated ZIPs and private copies on fixed NTFS."""
import argparse
import json
from pathlib import Path
import shutil
from statistics import median
import tempfile

import p02_benchmark
from p02_benchmark import (
    KEEP_FREE, MIB, QUICK, commands, file_record, measure, shared_allocation,
    storage, verify_output, work_allocation, zip_fixture,
)
from p03_profile import environment, load_report, verified_status


def run(binary, archive, record, expected, mode, command, traced):
    with tempfile.TemporaryDirectory(dir=archive.parent) as scratch:
        folder = Path(scratch)
        source = folder / archive.name
        shutil.copyfile(archive, source)
        if file_record(source) != record:
            raise ValueError('Archive copy differs')
        before = shared_allocation(source)
        result = measure([binary, *command], folder, work_allocation(folder), environment(traced))
        log = result.pop('log')
        if result['returncode'] or result['peakWorkingSetBytes'] is None:
            raise RuntimeError(log.replace(str(folder), '<trial>'))
        verify_output(folder / 'out', expected)
        state = verified_status(binary, folder)
        if mode == 'safe':
            if file_record(source) != record:
                raise ValueError('Safe changed the archive')
        else:
            released = before - shared_allocation(source)
            if released <= 0 or state.get('recordedAllocatedRelease', released) != released:
                raise ValueError('Release differs from journal')
            result['released'] = released
        if traced:
            result['profile'] = load_report(folder / 'timings.json')
        result['verified'] = len(expected)
        result['samples'] = len(result['samples'])
        return result


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('output', type=Path)
    parser.add_argument('baseline', type=Path)
    parser.add_argument('--candidate', type=Path)
    parser.add_argument('--pairs', type=int, default=0, help='zero selects separate profiling runs')
    parser.add_argument('--cases', nargs='+', choices=QUICK, default=QUICK)
    parser.add_argument('--disk-probe', action='store_true',
                        help='separate Safe allocation check at 2 ms, not for timing')
    args = parser.parse_args()
    reserves, modes = (KEEP_FREE, None), ('safe', 'max-space')
    if args.disk_probe:
        if not args.pairs:
            parser.error('the allocation check requires pairs')
        p02_benchmark.SAMPLE_SECONDS = 0.002
        reserves, modes = (KEEP_FREE,), ('safe',)
    if args.pairs < 0 or (args.pairs and not args.candidate):
        parser.error('paired times require both builds')
    folder = args.output.resolve().parent
    disk = storage(folder)
    if disk != dict(filesystem='NTFS', fixed=True) or shutil.disk_usage(folder).free < 4096 * MIB:
        raise RuntimeError('Need local NTFS with 4 GiB headroom')
    binaries = {'base': args.baseline.resolve()}
    if args.candidate:
        binaries['candidate'] = args.candidate.resolve()
    with args.output.open('x', encoding='utf-8') as out:
        def save(row):
            print(json.dumps(row), file=out, flush=True)

        save(dict(disk=disk, sample_seconds=p02_benchmark.SAMPLE_SECONDS,
                  builds={k: file_record(v) for k, v in binaries.items()}))
        for case in args.cases:
            with tempfile.TemporaryDirectory(dir=folder) as scratch:
                (archive,), expected, _ = zip_fixture(case, Path(scratch))
                record = file_record(archive)
                save(dict(case=case, archive=record, files=len(expected)))
                for reserve in reserves:
                    for mode in modes:
                        _, cmd = commands('arcsafe', mode, case, archive.name, reserve)
                        times = {key: [] for key in binaries}
                        for pair in range(args.pairs or 1):
                            for key in (reversed(binaries) if pair % 2 else binaries):
                                result = run(binaries[key], archive, record, expected, mode, cmd,
                                             not args.pairs)
                                save(dict(case=case, mode=mode, reserve=reserve, cmd=cmd, pair=pair,
                                          build=key, **result))
                                times[key].append(result['seconds'])
                        print(case, reserve, mode, [round(median(t), 4) for t in times.values()],
                              flush=True)


if __name__ == '__main__':
    main()
