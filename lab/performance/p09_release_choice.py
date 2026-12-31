"""Validate the experimental Max-Space preference on disposable NTFS ZIPs."""

import argparse
import json
from pathlib import Path
import re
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
from p03_profile import environment, generated_zip, invoke, load_report, verified_status


EOF = 'Reverse truncation'
STREAM = 'Member streaming'
METRICS = ('seconds', 'peakWorkingSetBytes', 'peakAdditionalJobBytes', 'peakVolumeUsedDeltaBytes')
PROFILES = {'eof': ['--eof-only'], 'least-space': [], 'prefer-speed': ['--prefer-speed']}


def options(mode='max-space', reserve=0, extra=()):
    args = ['sample.zip', '-o', 'out', '--journal', 'job.journal', '--mode', mode, '--workers', '1']
    if reserve:
        args += ['--keep-free', str(reserve)]
    return args + list(extra)


def strategy(log):
    values = set(re.findall(r'^Release strategy: (.+)$', log, re.MULTILINE))
    if len(values) != 1:
        raise ValueError(f'Expected one concrete release strategy, got {values}')
    return values.pop()


def trial(binary, root, archive, original, expected, args, expected_strategy):
    with tempfile.TemporaryDirectory(dir=root, prefix='run-') as scratch:
        folder = Path(scratch)
        source = folder / archive.name
        shutil.copyfile(archive, source)
        if file_record(source) != original:
            raise ValueError('Disposable source differs from the ZIP fixture')
        allocated_before = shared_allocation(source)
        result = measure([binary, *args], folder, work_allocation(folder), environment(True))
        if result['returncode'] or result['peakWorkingSetBytes'] is None:
            raise ValueError(result['log'].replace(str(folder), '<trial>'))
        selected = strategy(result['log'])
        if selected != expected_strategy:
            raise ValueError(f'Expected {expected_strategy}, selected {selected}')
        verify_output(folder / 'out', expected)
        state = verified_status(binary, folder)
        source_after = file_record(source)
        released = allocated_before - shared_allocation(source)
        if released <= 0 or (selected == EOF and source_after['bytes'] != 0):
            raise ValueError('Expected actual release from the disposable source')
        if selected == STREAM and (source_after['bytes'] != original['bytes']
                                   or state['recordedAllocatedRelease'] != released):
            raise ValueError('Streaming release disagrees with the verified checkpoint')
        return dict(**{key: result[key] for key in METRICS}, strategy=selected,
                    samples=result['samples'], source_after=source_after, released_bytes=released,
                    timings=load_report(folder / 'timings.json'))


def span(values):
    return dict(median=median(values), minimum=min(values), maximum=max(values))


def benchmark(binary, root, rounds, calibrate=False):
    results = {}
    for name, method, holdout_size in (('stored', zipfile.ZIP_STORED, 112),
                                      ('deflate', zipfile.ZIP_DEFLATED, 48)):
        folder = root / name
        folder.mkdir()
        size = 96 if calibrate else holdout_size
        archive, expected = generated_zip(folder, [('payload.bin', size * MIB)], method)
        original = file_record(archive)
        for reserve in (0, KEEP_FREE):
            preferred = STREAM if reserve else EOF
            choices = {'eof': EOF, 'least-space': STREAM}
            if not calibrate:
                choices['prefer-speed'] = preferred
            commands = {label: ['extract', *options(reserve=reserve, extra=PROFILES[label]), '--yes']
                        for label in choices}
            rows = []
            for number in range(1, rounds + 1):
                order = list(choices) if number % 2 else list(reversed(choices))
                for label in order:
                    row = trial(binary, root, archive, original, expected, commands[label], choices[label])
                    rows.append(dict(profile=label, round=number, **row))
            for label in (EOF, STREAM):
                hashes = {row['source_after']['sha256'] for row in rows if row['strategy'] == label}
                if len(hashes) != 1:
                    raise ValueError('Trials with the same strategy disagreed on the source ranges')
            summary = {label: {metric: span([row[metric] for row in rows if row['profile'] == label])
                               for metric in METRICS} for label in choices}
            results[f'{name}-{reserve // MIB}MiB-reserve'] = dict(
                source_before=original, expected=expected, commands=commands, rows=rows, summary=summary)
    return results


def interrupt(binary, folder, args, point, kill):
    with subprocess.Popen([binary, *args, '--checkpoint-stdio'], cwd=folder,
                          env=environment(False), stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as child:
        watchdog = threading.Timer(120, child.kill)
        watchdog.start()
        checkpoints = []
        try:
            for line in child.stdout:
                if not line.startswith(b'CHECKPOINT '):
                    continue
                checkpoint = line.decode('ascii').strip()
                checkpoints.append(checkpoint)
                if checkpoint == f'CHECKPOINT 1 {point}':
                    if kill:
                        child.kill()
                    else:
                        child.stdin.write(b'stop\n')
                        child.stdin.flush()
                    code = child.wait(timeout=15)
                    if code == 0:
                        raise ValueError('Interrupted process finished successfully')
                    return dict(exit=code, checkpoints=checkpoints)
                child.stdin.write(b'continue\n')
                child.stdin.flush()
            raise ValueError(f'Child did not reach {point}')
        finally:
            watchdog.cancel()
            if child.poll() is None:
                child.kill()


def recover(binary, old, root, archive, expected):
    original = file_record(archive)
    outcomes = []
    for writer, reserve, extra, point, kill, selected in (
        (binary, 0, ['--prefer-speed'], 'BeforeTruncate', False, EOF),
        (binary, 0, ['--prefer-speed'], 'Truncated', True, EOF),
        (binary, KEEP_FREE, ['--prefer-speed'], 'StreamChunkReady', False, STREAM),
        (binary, KEEP_FREE, ['--prefer-speed'], 'StreamHoleZeroed', True, STREAM),
        (old, 0, ['--eof-only'], 'Truncated', True, EOF),
    ):
        with tempfile.TemporaryDirectory(dir=root, prefix='recovery-') as scratch:
            folder = Path(scratch)
            source = folder / archive.name
            shutil.copyfile(archive, source)
            args = ['extract', *options(reserve=reserve, extra=extra), '--yes']
            stopped = interrupt(writer, folder, args, point, kill)
            retained = file_record(source)
            journal = file_record(folder / 'job.journal')
            if (retained != original) != kill:
                raise ValueError(f'Unexpected source bytes at {point}')
            invoke(binary, ['resume', 'job.journal'], folder, expected_exit=1)
            if file_record(source) != retained or file_record(folder / 'job.journal') != journal:
                raise ValueError('Resume without consent modified the source or journal')
            resume = ['resume', 'job.journal', '--yes']
            _, stdout, stderr = invoke(binary, resume, folder)
            if strategy(stdout + stderr) != selected or 'Speed preference:' in stdout + stderr:
                raise ValueError('Resume did not use the journal strategy directly')
            verify_output(folder / 'out', expected)
            outcomes.append(dict(writer='older' if writer == old else 'candidate',
                                 extraction_args=args, stop=stopped, point=point, killed=kill,
                                 source_at_stop=retained, journal_at_stop=journal, resume_args=resume,
                                 strategy=selected, source_after=file_record(source),
                                 checkpoint=verified_status(binary, folder)))
    for selected in (EOF, STREAM):
        if len({row['source_after']['sha256'] for row in outcomes if row['strategy'] == selected}) != 1:
            raise ValueError('Recovery disagreed on the final source bytes')
    return outcomes


def review(binary, old, root, archive, expected):
    with tempfile.TemporaryDirectory(dir=root, prefix='review-') as scratch:
        folder = Path(scratch)
        source = folder / archive.name
        shutil.copyfile(archive, source)
        original = file_record(source)
        extra = ['--prefer-speed']
        _, plan, _ = invoke(binary, ['plan', *options(extra=extra)], folder)
        _, smart, _ = invoke(binary, ['plan', *options(mode='smart', extra=extra)], folder)
        _, _, denial = invoke(binary, ['extract', *options(extra=extra)], folder, expected_exit=1)
        if strategy(plan) != EOF or 'Smart recommendation: safe' not in smart or '--yes' not in denial:
            raise ValueError('Initial review did not preserve Safe priority and consent')
        eof = int(re.search(r'^Truncation estimate: (\d+) bytes', plan, re.MULTILINE)[1])
        sparse = int(re.search(r'^Sparse streaming estimate: (\d+) bytes', plan, re.MULTILINE)[1])
        between = shutil.disk_usage(folder).free - (eof + sparse) // 2
        _, only, _ = invoke(binary, ['plan', *options(mode='smart', reserve=between, extra=extra)], folder)
        short = shutil.disk_usage(folder).free - sparse + 16 * MIB
        _, refused, _ = invoke(binary, ['plan', *options(reserve=short, extra=extra)], folder)
        invoke(binary, ['extract', *options(reserve=short, extra=extra), '--yes', '--wait-for-space'],
               folder, expected_exit=3)
        _, game, _ = invoke(binary, ['plan', *options(mode='game')], folder)
        _, older_game, _ = invoke(old, ['plan', *options(mode='game')], folder)
        game_lines = [line for line in game.splitlines() if line.startswith(('Game ', 'Release strategy:'))]
        old_game_lines = [line for line in older_game.splitlines() if line.startswith(('Game ', 'Release strategy:'))]
        if not game_lines or game_lines != old_game_lines:
            raise ValueError('Game review changed relative to the previous build')
        if (strategy(only) != STREAM or 'Smart recommendation: max-space' not in only
                or 'Only one eligible plan fits' not in only or 'Refused:' not in refused
                or 'No eligible plan fits' not in refused):
            raise ValueError('The review did not respect the available space')
        if file_record(source) != original or (folder / 'out').exists() or (folder / 'job.journal').exists():
            raise ValueError('Planning or declining to consent wrote to the job')
        invoke(binary, ['extract', *options(mode='smart', extra=extra)], folder)
        verify_output(folder / 'out', expected)
        if file_record(source) != original:
            raise ValueError('Smart changed the source when Safe fit')
        fallback = folder / 'fallback'
        fallback.mkdir()
        generated_zip(fallback, [('first.bin', 2 * MIB), ('second.bin', 48 * MIB)], zipfile.ZIP_STORED)
        _, default, _ = invoke(binary, ['plan', *options()], fallback)
        _, unknown, _ = invoke(binary, ['plan', *options(extra=extra)], fallback)
        if strategy(unknown) != strategy(default) or 'using the lower modeled peak' not in unknown:
            raise ValueError('Review without timing evidence did not preserve the lower peak')
        return dict(source_before=original, source_after=file_record(source), expected=expected,
                    plan=plan.replace(str(folder), '<trial>'), smart=smart.replace(str(folder), '<trial>'),
                    consent_error=denial.replace(str(folder), '<trial>'), game=game_lines,
                    only_fit=only.replace(str(folder), '<trial>'), refusal=refused.replace(str(folder), '<trial>'),
                    fallback=unknown.replace(str(folder), '<trial>'))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--older', type=Path)
    parser.add_argument('--work', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--rounds', type=int, default=5)
    parser.add_argument('--calibrate', action='store_true')
    args = parser.parse_args()
    if args.older and args.calibrate:
        parser.error('Select either calibration or recovery')
    if not args.older and args.rounds < (1 if args.calibrate else 5):
        parser.error('Use at least five rounds for a holdout comparison')
    work = args.work.resolve(strict=True)
    binary = args.binary.resolve(strict=True)
    volume = storage(work)
    free = shutil.disk_usage(work).free
    if volume != {'filesystem': 'NTFS', 'fixed': True} or not 2**30 < free < 2**40:
        parser.error('Use fixed local NTFS with 1 GiB to 1 TiB free for keep-free simulation')
    if args.output.exists():
        parser.error('Use a new evidence filename')

    evidence = dict(seed=SEED, binary=file_record(binary), storage=volume, free_bytes=free,
                    sample_interval_seconds=SAMPLE_SECONDS)
    with tempfile.TemporaryDirectory(dir=work, prefix='p09-') as scratch:
        root = Path(scratch)
        if args.older:
            old = args.older.resolve(strict=True)
            archive, expected = generated_zip(root, [('payload.bin', 64 * MIB)], zipfile.ZIP_STORED)
            evidence.update(older=file_record(old), review=review(binary, old, root, archive, expected),
                            recovery=recover(binary, old, root, archive, expected))
        else:
            evidence['cases'] = benchmark(binary, root, args.rounds, args.calibrate)
    with args.output.open('x', encoding='utf-8') as stream:
        json.dump(evidence, stream, indent=2)
        stream.write('\n')


if __name__ == '__main__':
    main()
