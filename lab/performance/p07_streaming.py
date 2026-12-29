"""Compare Release builds on single-member ZIP streams on disposable NTFS paths."""

import argparse
import json
from pathlib import Path
import shutil
from statistics import median
import subprocess
import tempfile
import threading
import zipfile

from p02_benchmark import (
    KEEP_FREE, MIB, SAMPLE_SECONDS, SEED, file_record, measure, shared_allocation,
    storage, verify_output, work_allocation,
)
from p03_profile import (
    environment, extract_options, generated_zip, invoke, load_report, stop_at, verified_status,
)


METRICS = ('seconds', 'peakWorkingSetBytes', 'peakAdditionalJobBytes', 'peakVolumeUsedDeltaBytes')
METHODS = {'stored': zipfile.ZIP_STORED, 'deflate': zipfile.ZIP_DEFLATED}


def trial(binary, root, archive, original, expected, command):
    with tempfile.TemporaryDirectory(dir=root, prefix='trial-') as scratch:
        folder = Path(scratch)
        source = folder / archive.name
        shutil.copyfile(archive, source)
        if file_record(source) != original:
            raise ValueError('Trial input differs from the generated archive')
        allocated = shared_allocation(source)
        result = measure([binary, *command], folder, work_allocation(folder), environment(True))
        if result['returncode'] or result['peakWorkingSetBytes'] is None:
            raise ValueError(result['log'].replace(str(folder), '<trial>'))
        verify_output(folder / 'out', expected)
        state = verified_status(binary, folder)
        released = allocated - shared_allocation(source)
        if released <= 0 or state['recordedAllocatedRelease'] != released:
            raise ValueError('No verified streaming release')
        timing = load_report(folder / 'timings.json')
        return dict(
            **{metric: result[metric] for metric in METRICS}, samples=result['samples'],
            source_after=file_record(source), released_bytes=released, checkpoint=state,
            timing=timing,
        )


def span(values):
    return dict(median=median(values), minimum=min(values), maximum=max(values))


def summarize(rows, binaries):
    return {
        label: {metric: span([row[metric] for row in rows if row['build'] == label])
                for metric in METRICS}
        for label in binaries
    }


def exhaust_headroom(binary, options, folder, reserve):
    # A small disposable allocation consumes the simulated headroom above the
    # configured reserve, while the real volume still has ample free space.
    with tempfile.TemporaryFile(dir=folder) as errors, tempfile.TemporaryFile(dir=folder) as filler:
        command = [binary, 'extract', *options, '--yes', '--checkpoint-stdio']
        with subprocess.Popen(command, cwd=folder, env=environment(False), stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=errors) as child:
            watchdog = threading.Timer(120, child.kill)
            watchdog.start()
            free_under_pressure = None
            checkpoints = []
            try:
                for line in child.stdout:
                    if not line.startswith(b'CHECKPOINT '):
                        continue
                    checkpoint = line.decode('ascii').strip()
                    checkpoints.append(checkpoint)
                    if checkpoint == 'CHECKPOINT 1 StreamBatchWriting' and free_under_pressure is None:
                        block = bytes(MIB)
                        for _ in range(96):
                            filler.write(block)
                        filler.flush()
                        free_under_pressure = shutil.disk_usage(folder).free
                    child.stdin.write(b'continue\n')
                    child.stdin.flush()
                exit_code = child.wait(timeout=15)
            finally:
                watchdog.cancel()
                if child.poll() is None:
                    child.kill()
        errors.seek(0)
        if (exit_code != 3 or b'Cannot keep ' not in errors.read()
                or free_under_pressure is None or free_under_pressure >= reserve
                or 'CHECKPOINT 1 StreamChunkReady' in checkpoints):
            raise ValueError('The live write guard did not stop at the simulated reserve')
        return dict(exit=exit_code, checkpoints=checkpoints, free_under_pressure=free_under_pressure)


def recovery(binaries, work):
    reader = binaries['after']
    with tempfile.TemporaryDirectory(dir=work, prefix='p07-resume-') as scratch:
        root = Path(scratch)
        archive, expected = generated_zip(root, [('payload.bin', 96 * MIB)], zipfile.ZIP_DEFLATED)
        original = file_record(archive)
        rows = []
        for writer, point, kill, tight in (
            ('after', 'StreamChunkReady', False, False),
            ('after', 'StreamHoleZeroed', True, False),
            ('before', 'StreamHoleZeroed', True, False),
            ('after', 'StreamBatchWriting', False, True),
        ):
            with tempfile.TemporaryDirectory(dir=root, prefix='trial-') as folder_name:
                folder = Path(folder_name)
                source = folder / archive.name
                shutil.copyfile(archive, source)
                free = shutil.disk_usage(folder).free
                reserve = free - 80 * MIB if tight else KEEP_FREE
                options = extract_options(archive, 'max-space', 1, ['--stream=16'])
                options[options.index('--keep-free') + 1] = str(reserve)
                if tight:
                    eof_options = [*options[:-1], '--eof-only']
                    _, plan, _ = invoke(reader, ['plan', *eof_options], folder)
                    if 'Refused: Insufficient' not in plan:
                        raise ValueError('The reserve did not constrain the EOF-only plan')
                    stopped = exhaust_headroom(reader, options, folder, reserve)
                else:
                    stopped = stop_at(binaries[writer], ['extract', *options, '--yes'], folder,
                                      point, measured=False, kill=kill)
                source_at_stop = file_record(source)
                changed = point == 'StreamHoleZeroed'
                if not stopped['exit'] or (source_at_stop != original) != changed:
                    raise ValueError(f'Unexpected source state at {point}')
                journal = folder / 'job.journal'
                journal_at_stop = file_record(journal)
                invoke(reader, ['resume', journal.name], folder, expected_exit=1)
                if file_record(source) != source_at_stop or file_record(journal) != journal_at_stop:
                    raise ValueError('The consent refusal changed the source or journal')
                elapsed, _, _ = invoke(reader, ['resume', journal.name, '--yes'], folder,
                                       measured=True)
                free_after = shutil.disk_usage(folder).free
                if tight and free_after < reserve:
                    raise ValueError('Resume used the reserved space')
                verify_output(folder / 'out', expected)
                rows.append(dict(writer=writer, point=point, terminated=kill, stop=stopped,
                                 source_at_stop=source_at_stop, journal_at_stop=journal_at_stop,
                                 source_after=file_record(source), resume_seconds=elapsed,
                                 free_before=free, free_after=free_after, reserve=reserve,
                                 checkpoint=verified_status(reader, folder),
                                 resume_timing=load_report(folder / 'timings.json')))
        if len({row['source_after']['sha256'] for row in rows}) != 1:
            raise ValueError('Recovery disagreed on which source ranges to release')
        return dict(expected=expected, source_before=original, recoveries=rows)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--before', type=Path, required=True)
    parser.add_argument('--after', type=Path)
    parser.add_argument('--work', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--rounds', type=int, default=5)
    parser.add_argument('--recovery-only', action='store_true')
    args = parser.parse_args()
    if args.recovery_only and not args.after:
        parser.error('--recovery-only requires --after')
    if args.rounds < (5 if args.after else 1):
        parser.error('Use at least five rounds for a comparison')
    binaries = {'before': args.before.resolve(strict=True)}
    if args.after:
        binaries['after'] = args.after.resolve(strict=True)
    work = args.work.resolve(strict=True)
    volume = storage(work)
    free = shutil.disk_usage(work).free
    if volume != {'filesystem': 'NTFS', 'fixed': True} or free < 2**30:
        parser.error('The work directory needs fixed local NTFS with at least 1 GiB free')
    if args.output.exists():
        parser.error('Use a new evidence filename')

    details = dict(seed=SEED, volume=volume, free_bytes=free,
                   binaries={label: file_record(binary) for label, binary in binaries.items()})
    if args.recovery_only:
        details.update(recovery(binaries, work))
    else:
        details.update(reserve_bytes=KEEP_FREE, sample_interval_seconds=SAMPLE_SECONDS,
                       cases=benchmark(binaries, work, args.rounds))
    with args.output.open('x', encoding='utf-8') as stream:
        json.dump(details, stream, indent=2)
        stream.write('\n')


def benchmark(binaries, work, rounds):
    cases = {}
    with tempfile.TemporaryDirectory(dir=work, prefix='p07-') as scratch:
        root = Path(scratch)
        for name, method in METHODS.items():
            fixture = root / name
            fixture.mkdir()
            archive, expected = generated_zip(fixture, [('payload.bin', 96 * MIB)], method)
            original = file_record(archive)
            command = ['extract', *extract_options(archive, 'max-space', 1, ['--stream=16']), '--yes']
            rows = []
            for number in range(1, rounds + 1):
                order = tuple(binaries) if number % 2 else tuple(reversed(binaries))
                for label in order:
                    row = trial(binaries[label], root, archive, original, expected, command)
                    rows.append(dict(build=label, round=number, **row))
            if len({row['source_after']['sha256'] for row in rows}) != 1:
                raise ValueError('Trials disagreed on the released source ranges')
            cases[name] = dict(args=command, expected=expected, source_before=original,
                               trials=rows, summary=summarize(rows, binaries))
    return cases


if __name__ == '__main__':
    main()
