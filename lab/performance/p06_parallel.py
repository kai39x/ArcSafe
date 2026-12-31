"""Compare independent ZIP decode batches on disposable Windows NTFS inputs."""

import argparse
import json
from pathlib import Path
import shutil
import statistics
import tempfile
import zipfile

from p02_benchmark import (
    KEEP_FREE, MIB, SAMPLE_SECONDS, SEED, file_record, measure, storage,
    verify_output, work_allocation,
)
from p03_profile import (
    environment, extract_options, fixture, generated_zip, invoke, load_report, stop_at,
    verified_status,
)


def distribution(values):
    return dict(median=statistics.median(values), minimum=min(values), maximum=max(values))


def trial(binary, root, archive, reference, expected, workers, round_number, version):
    with tempfile.TemporaryDirectory(dir=root, prefix='trial-') as scratch:
        folder = Path(scratch)
        source = folder / archive.name
        shutil.copyfile(archive, source)
        if file_record(source) != reference:
            raise ValueError('The trial archive differs from the generated reference')
        args = ['extract', *extract_options(archive, 'safe', workers, [])]
        measured = measure([binary, *args], folder, work_allocation(folder), environment(True))
        if measured['returncode'] or not measured['peakWorkingSetBytes']:
            raise ValueError(measured['log'].replace(str(folder), '<trial>'))
        verify_output(folder / 'out', expected)
        if file_record(source) != reference:
            raise ValueError('Safe changed the source archive')
        status = verified_status(binary, folder)
        timing = load_report(folder / 'timings.json')
        counters = timing['counters']
        if counters['published_entries'] != len(expected) or counters.get('released_source_bytes'):
            raise ValueError('Unexpected publication or source release')
        buffered = (counters.get('parallel_buffered_entries', 0)
                    - counters.get('parallel_fallback_strict_zip_decode', 0))
        if not 0 <= buffered <= len(expected) or (buffered and not timing['batch_widths']):
            raise ValueError('Invalid batch accounting')
        return dict(version=version, workers=workers, round=round_number, args=args,
                    seconds=measured['seconds'], peakWorkingSetBytes=measured['peakWorkingSetBytes'],
                    peakAdditionalJobBytes=measured['peakAdditionalJobBytes'],
                    peakVolumeUsedDeltaBytes=measured['peakVolumeUsedDeltaBytes'],
                    samples=measured['samples'], buffered_entries=buffered,
                    serial_entry_rate=1 - buffered / len(expected),
                    source_after=reference, status=status, timing=timing)


def summarize(rows):
    fields = ('seconds', 'peakWorkingSetBytes', 'peakAdditionalJobBytes',
              'peakVolumeUsedDeltaBytes', 'serial_entry_rate')
    return {
        **{field: distribution([row[field] for row in rows]) for field in fields},
        'peak_buffer_bytes': distribution([
            row['timing']['counters'].get('parallel_peak_buffer_bytes', 0) for row in rows
        ]),
        'worker_decode_ns': distribution([row['timing']['worker_decode_ns'] for row in rows]),
        'stage_elapsed_ns': {stage: distribution([
            row['timing']['stages'].get(stage, {}).get('elapsed_ns', 0) for row in rows
        ]) for stage in ('parallel_batch', 'parallel_spawn', 'parallel_join', 'space_check')},
    }


def recovery_checks(binaries, root):
    fixture_dir = root / 'recovery'
    fixture_dir.mkdir()
    archive, expected = generated_zip(fixture_dir,
                                      [('a.bin', MIB), ('b.bin', MIB), ('c.bin', MIB)],
                                      zipfile.ZIP_DEFLATED)
    original = file_record(archive)
    rows = []
    for writer, point, kill in (('after', 'BeforeTruncate', False),
                                ('after', 'Truncated', True),
                                ('before', 'Truncated', True)):
        with tempfile.TemporaryDirectory(dir=root, prefix='recovery-') as scratch:
            folder = Path(scratch)
            source = folder / archive.name
            shutil.copyfile(archive, source)
            args = ['extract', *extract_options(source, 'max-space', 4, ['--eof-only']), '--yes']
            stop = stop_at(binaries[writer], args, folder, point, measured=True, kill=kill)
            retained = file_record(source)
            if not stop['exit'] or (retained['bytes'] < original['bytes']) != kill:
                raise ValueError('Unexpected source length at the interruption')
            if not kill:
                timing = load_report(folder / 'timings.json', success=False)
                if retained != original or timing['batch_widths'] != {'3': 1}:
                    raise ValueError('Expected an intact source and one buffered batch before the cut')
                stop['timing'] = timing
            candidate = binaries['after']
            invoke(candidate, ['resume', 'job.journal'], folder, expected_exit=1)
            if file_record(source) != retained:
                raise ValueError('Refusing consent changed the source')
            invoke(candidate, ['resume', 'job.journal', '--yes'], folder, True, 'resume.json')
            verify_output(folder / 'out', expected)
            final = file_record(source)
            if final['bytes'] != 0:
                raise ValueError('The resumed EOF cut left source bytes behind')
            rows.append(dict(writer=writer, point=point, killed=kill, args=args, stop=stop,
                             retained_source=retained, final_source=final,
                             verified_status=verified_status(candidate, folder),
                             resume_timing=load_report(folder / 'resume.json')))
    return dict(original=original, expected=expected, rows=rows)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--before', type=Path, required=True)
    parser.add_argument('--after', type=Path)
    parser.add_argument('--work', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--case', choices=('deflate', 'budget'), action='append')
    parser.add_argument('--workers', type=int, nargs='+', choices=(1, 2, 4), default=[1, 2, 4])
    parser.add_argument('--rounds', type=int, default=5)
    parser.add_argument('--recovery-only', action='store_true')
    args = parser.parse_args()
    if args.rounds < 1 or (args.after and not args.recovery_only and args.rounds < 5) or args.output.exists():
        parser.error('Choose a new output and at least five rounds when comparing builds')
    if args.recovery_only and not args.after:
        parser.error('Recovery checks require both builds')
    if len(set(args.workers)) != len(args.workers):
        parser.error('Specify each worker count only once')
    binaries = {'before': args.before.resolve(strict=True)}
    if args.after:
        binaries['after'] = args.after.resolve(strict=True)
    work = args.work.resolve(strict=True)
    volume = storage(work)
    free = shutil.disk_usage(work).free
    if volume != {'filesystem': 'NTFS', 'fixed': True} or free < 2**30:
        parser.error('Trials require at least 1 GiB free on fixed local NTFS')
    with tempfile.TemporaryDirectory(dir=work, prefix='p06-') as scratch:
        root = Path(scratch)
        report = dict(storage=volume, free_bytes=free, reserve_bytes=KEEP_FREE, seed=SEED,
                      sample_seconds=SAMPLE_SECONDS, cache='normal OS cache; new source copy and SHA-256',
                      binaries={name: dict(**file_record(binary), version=invoke(
                          binary, ['version'], root)[1].strip()) for name, binary in binaries.items()},
                      rounds=args.rounds, cases={})
        if args.recovery_only:
            report['recovery'] = recovery_checks(binaries, root)
        for case in [] if args.recovery_only else (args.case or ('deflate', 'budget')):
            if case == 'deflate':
                archive, expected = fixture('deflate', root / case)
            else:
                folder = root / case
                folder.mkdir()
                entries = [('a.bin', 23 * MIB), ('b.bin', 23 * MIB)]
                archive, expected = generated_zip(folder, entries, zipfile.ZIP_DEFLATED)
            reference = file_record(archive)
            with zipfile.ZipFile(archive) as bundle:
                packed_bytes = {entry.filename: entry.compress_size for entry in bundle.infolist()}
            rows = []
            for round_number in range(1, args.rounds + 1):
                order = [(count, version) for count in args.workers for version in binaries]
                if round_number % 2 == 0:
                    order.reverse()
                for count, version in order:
                    rows.append(trial(binaries[version], root, archive, reference, expected,
                                      count, round_number, version))
                print(f'{case}: completed round {round_number}', flush=True)
            report['cases'][case] = dict(archive=reference, expected=expected,
                                         packed_bytes=packed_bytes, rows=rows, summary={
                f'{version}/{count}': summarize([row for row in rows
                                                if row['version'] == version and row['workers'] == count])
                for count in args.workers for version in binaries
            })
    with args.output.open('x', encoding='utf-8') as stream:
        json.dump(report, stream, indent=2, allow_nan=False)
        stream.write('\n')


if __name__ == '__main__':
    main()
