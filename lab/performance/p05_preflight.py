"""Compare two Release builds and interrupt streaming on disposable NTFS inputs."""

import argparse
import json
from pathlib import Path
import shutil
import tempfile

from p02_benchmark import (
    file_record, measure, shared_allocation, storage, verify_output, work_allocation,
)
from p03_profile import (
    environment, extract_options, fixture, invoke, load_report, stop_at, verified_status,
)


def run_trial(binary, root, archive, expected, args, version, round_number):
    with tempfile.TemporaryDirectory(dir=root, prefix='trial-') as scratch:
        folder = Path(scratch)
        source = folder / archive.name
        shutil.copyfile(archive, source)
        before = file_record(source)
        if before != file_record(archive):
            raise ValueError('The trial source differs from the reference archive')
        source_allocation = shared_allocation(source)
        result = measure([binary, *args], folder, work_allocation(folder), environment(True))
        if result['returncode']:
            raise ValueError(result['log'].replace(str(folder), '<trial>'))
        verify_output(folder / 'out', expected)
        state = verified_status(binary, folder)
        timing = load_report(folder / 'timings.json')
        released = source_allocation - shared_allocation(source)
        if released <= 0 or not timing['first_publish_ns']:
            raise ValueError('The streaming run did not release space and publish output')
        stages = timing['stages']
        return dict(
            version=version, round=round_number, source_before=before,
            source_after=file_record(source), released_bytes=released, checkpoint=state,
            extract_seconds=result['seconds'], first_publish_ns=timing['first_publish_ns'],
            preflight_stages={name: value for name, value in stages.items() if name in (
                'initial_preflight', 'execution_preflight', 'restart_index', 'restart_index_proof',
                'source_fingerprint', 'source_read',
            )},
            preflight_calls=timing['counters']['preflight_calls'],
            reused_indexes=timing['counters'].get('deflate_indexes_reused', 0),
            peak_working_set_bytes=result['peakWorkingSetBytes'],
            peak_additional_job_bytes=result['peakAdditionalJobBytes'],
            peak_volume_used_delta_bytes=result['peakVolumeUsedDeltaBytes'],
            samples=result['samples'],
        )


def recovery(writer, reader, root, archive, expected, args, point, kill):
    with tempfile.TemporaryDirectory(dir=root, prefix='recovery-') as scratch:
        folder = Path(scratch)
        source = folder / archive.name
        shutil.copyfile(archive, source)
        original = file_record(source)
        interrupted = stop_at(writer, args, folder, point, measured=True, kill=kill)
        stopped = file_record(source)
        if not interrupted['exit'] or (stopped != original) != kill:
            raise ValueError(f'Unexpected interruption result at {point}')
        invoke(reader, ['resume', 'job.journal'], folder, expected_exit=1)
        if file_record(source) != stopped:
            raise ValueError('Refusing consent changed the archive')
        invoke(reader, ['resume', 'job.journal', '--yes'], folder, measured=True)
        verify_output(folder / 'out', expected)
        return dict(point=point, killed=kill, interrupted=interrupted, source_at_stop=stopped,
                    final_source=file_record(source), checkpoint=verified_status(reader, folder))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--before', required=True, type=Path)
    parser.add_argument('--after', required=True, type=Path)
    parser.add_argument('--work', required=True, type=Path)
    parser.add_argument('--output', required=True, type=Path)
    parser.add_argument('--rounds', type=int, default=5)
    args = parser.parse_args()
    if args.rounds < 5:
        parser.error('Use at least five rounds per build')
    binaries = {'before': args.before.resolve(strict=True), 'after': args.after.resolve(strict=True)}
    work = args.work.resolve(strict=True)
    volume = storage(work)
    free = shutil.disk_usage(work).free
    if volume != {'filesystem': 'NTFS', 'fixed': True} or free < 2**30:
        parser.error('The work directory needs fixed local NTFS with at least 1 GiB free')
    output = args.output.resolve()
    if output.exists():
        parser.error('Use a new output filename')
    rows = []
    with tempfile.TemporaryDirectory(dir=work, prefix='p05-') as scratch:
        root = Path(scratch)
        archive, expected = fixture('large-deflate', root / 'fixture')
        command = ['extract', *extract_options(archive, 'max-space', 1, ['--stream=16']), '--yes']
        for round_number in range(1, args.rounds + 1):
            order = tuple(binaries) if round_number % 2 else tuple(reversed(binaries))
            for version in order:
                rows.append(run_trial(binaries[version], root, archive, expected, command,
                                      version, round_number))
        if len({row['source_after']['sha256'] for row in rows}) != 1:
            raise ValueError('The builds disagreed on the released ranges')
        reference = binaries['after']
        recoveries = [
            recovery(reference, reference, root, archive, expected, command, 'StreamChunkReady', False),
            recovery(reference, reference, root, archive, expected, command, 'StreamHoleZeroed', True),
            recovery(binaries['before'], reference, root, archive, expected, command,
                     'StreamHoleZeroed', True),
        ]
        recoveries[-1]['writer'] = 'before'
        if any(row['final_source'] != rows[0]['source_after'] for row in recoveries):
            raise ValueError('Streaming recovery changed the released archive ranges')
    with output.open('x', encoding='utf-8') as stream:
        json.dump(dict(volume=volume, free_bytes=free, binaries={label: file_record(binary)
                       for label, binary in binaries.items()}, args=command, expected=expected,
                       trials=rows, recoveries=recoveries), stream, indent=2)
        stream.write('\n')


if __name__ == '__main__':
    main()
