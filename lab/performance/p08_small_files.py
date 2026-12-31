"""Measure small-file extraction and interrupted journal replay on disposable NTFS ZIPs."""

import argparse
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading
import zipfile

from p02_benchmark import (
    SAMPLE_SECONDS, SEED, file_record, measure, storage, verify_output, work_allocation,
)
from p03_profile import (
    environment, extract_options, fixture, generated_zip, invoke, load_report, stop_at,
    verified_status,
)
from p06_parallel import distribution


def stop_after_cuts(binary, command, folder, count):
    with subprocess.Popen([binary, *command, '--checkpoint-stdio'], cwd=folder,
                          env=environment(False), stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as child:
        watchdog = threading.Timer(240, child.kill)
        watchdog.start()
        try:
            for line in child.stdout:
                if line.startswith(b'CHECKPOINT ') and line.strip().endswith(b' CutRecorded'):
                    count -= 1
                    if count == 0:
                        child.kill()
                        return child.wait(timeout=15)
                child.stdin.write(b'continue\n')
                child.stdin.flush()
            raise ValueError('Child exited before the requested durable cut')
        finally:
            watchdog.cancel()
            if child.poll() is None:
                child.kill()


def status(binary, folder):
    _, stdout, _ = invoke(binary, ['status', 'job.journal', '--verify-json'], folder)
    return json.loads(stdout)


def trial(binary, root, source, expected, version, case, round_number):
    interrupted = case == 'resume-1536'
    with tempfile.TemporaryDirectory(dir=root, prefix=f'{case}-') as scratch:
        folder = Path(scratch)
        archive = folder / source.name
        shutil.copyfile(source, archive)
        source_before = file_record(source)
        if file_record(archive) != source_before:
            raise ValueError('Source copy differs from the generated fixture')
        before_resume = None
        if interrupted:
            extract = ['extract', archive.name, '-o', 'out', '--journal', 'job.journal',
                       '--mode', 'max-space', '--eof-only', '--yes']
            stopped = stop_after_cuts(binary, extract, folder, 1024)
            checkpoint = status(binary, folder)
            if checkpoint['done'] or checkpoint['completed'] != 1024 or not stopped:
                raise ValueError(f'Expected 1024 completed entries, got {checkpoint["completed"]}, '
                                 f'done={checkpoint["done"]}, exit={stopped}')
            replay, _, refusal = invoke(binary, ['resume', 'job.journal'], folder, True,
                                         'replay.json', expected_exit=1)
            if 'Pass --yes' not in refusal:
                raise ValueError('Read-only replay did not reach the consent check')
            before_resume = dict(killed_exit=stopped, completed=checkpoint['completed'],
                                 journal=file_record(folder / 'job.journal'), replay_seconds=replay,
                                 replay_timing=load_report(folder / 'replay.json', success=False))
            command = ['resume', 'job.journal', '--yes']
        else:
            command = ['extract', *extract_options(archive, 'max-space', 1, ['--eof-only']), '--yes']
        measured = measure([binary, *command], folder, work_allocation(folder), environment(True))
        if measured['returncode'] or not measured['peakWorkingSetBytes']:
            raise ValueError(measured['log'].replace(str(folder), '<trial>'))
        verify_output(folder / 'out', expected)
        end = verified_status(binary, folder)
        source_after = file_record(archive)
        if source_after['bytes'] != 0:
            raise ValueError('Unexpected source state after extraction')
        timing = load_report(folder / 'timings.json')
        published = len(expected) - (before_resume['completed'] if before_resume else 0)
        if end['completed'] != len(expected) or timing['counters']['published_entries'] != published:
            raise ValueError('Timing or status omitted publications')
        elapsed = measured['seconds']
        run = timing['stages']['run']['elapsed_ns'] / 1e9
        return dict(version=version, case=case, round=round_number, command=command,
                    source_before=source_before, source_after=source_after,
                    verified_entries=len(expected), files_per_second=published / elapsed,
                    run_seconds=run, seconds=elapsed, before_resume=before_resume, timing=timing,
                    **{key: measured[key] for key in (
                        'peakWorkingSetBytes', 'peakAdditionalJobBytes',
                        'peakVolumeUsedDeltaBytes', 'samples',
                    )})


def summarize(rows, binaries):
    metrics = ('files_per_second', 'seconds', 'run_seconds', 'peakWorkingSetBytes',
               'peakAdditionalJobBytes', 'peakVolumeUsedDeltaBytes')
    summary = {}
    for case in dict.fromkeys(row['case'] for row in rows):
        summary[case] = {}
        for build in binaries:
            group = [row for row in rows if row['case'] == case and row['version'] == build]
            stages = {stage for row in group for stage in row['timing']['stages']}
            summary[case][build] = result = {
                key: distribution([row[key] for row in group]) for key in metrics
            }
            result['timing'] = {
                stage: {
                    field: distribution([row['timing']['stages'].get(stage, {}).get(field, 0)
                                         for row in group])
                    for field in ('exclusive_ns', 'elapsed_ns', 'calls')
                } for stage in sorted(stages)
            }
            if group[0]['before_resume']:
                result['status_journal_read_ns'] = distribution([
                    row['before_resume']['replay_timing']['stages']['journal_read']['elapsed_ns']
                    for row in group
                ])
    return summary


def recovery(candidate, baseline, old, root):
    source, expected = generated_zip(root, [(f'group/f{i}.bin', 4096) for i in range(8)],
                                     zipfile.ZIP_STORED)
    original = file_record(source)
    scenarios = [('before-cut', candidate, 'BeforeTruncate'),
                 ('after-cut', candidate, 'Truncated'),
                 ('p07-torn-tail', baseline, 'Truncated'),
                 ('corrupt-frame', candidate, 'Truncated')]
    if old:
        scenarios.append(('p01-old-journal', old, 'Truncated'))
    results = {}
    for label, writer, point in scenarios:
        with tempfile.TemporaryDirectory(dir=root, prefix=f'{label}-') as scratch:
            folder = Path(scratch)
            archive = folder / source.name
            shutil.copyfile(source, archive)
            command = ['extract', archive.name, '-o', 'out', '--mode', 'max-space',
                       '--journal', 'job.journal', '--eof-only', '--yes']
            interruption = stop_at(writer, command, folder, point, False, point == 'Truncated')
            interrupted_source = file_record(archive)
            if (interrupted_source == original) != (point == 'BeforeTruncate'):
                raise ValueError('Source release does not match the interruption boundary')
            journal = folder / 'job.journal'
            intact = journal.read_bytes()
            if label == 'p07-torn-tail':
                journal.write_bytes(intact + b'\x01\x00\x00')
            if label == 'corrupt-frame':
                journal.write_bytes(intact[:-1] + bytes([intact[-1] ^ 1]))
            interrupted_journal = file_record(journal)
            outputs = {p.relative_to(folder).as_posix(): file_record(p)
                       for p in (folder / 'out').rglob('*') if p.is_file()}
            refusal_command = ['resume', journal.name]
            if label == 'corrupt-frame':
                refusal_command.append('--yes')
            _, _, reason = invoke(candidate, refusal_command, folder, expected_exit=1)
            expected_reason = ('Journal frame checksum mismatch' if label == 'corrupt-frame'
                               else 'Pass --yes')
            if (expected_reason not in reason or file_record(archive) != interrupted_source
                    or file_record(journal) != interrupted_journal
                    or outputs != {p.relative_to(folder).as_posix(): file_record(p)
                                   for p in (folder / 'out').rglob('*') if p.is_file()}):
                raise ValueError('Refused resume modified the fixture or reported the wrong error')
            if label == 'corrupt-frame':
                journal.write_bytes(intact)
            invoke(candidate, ['resume', journal.name, '--yes'], folder, True)
            verify_output(folder / 'out', expected)
            completed = verified_status(candidate, folder)
            if archive.stat().st_size != 0 or completed['completed'] != len(expected):
                raise ValueError('Recovery did not complete the planned release')
            results[label] = dict(writer_sha256=file_record(writer)['sha256'],
                                  journal_magic=intact[:9].decode('ascii'),
                                  interruption=interruption, source_at_stop=interrupted_source,
                                  journal_at_refusal=interrupted_journal, refusal=expected_reason,
                                  verified_entries=len(expected), source_after=file_record(archive),
                                  timing=load_report(folder / 'timings.json'))
    return dict(source=original, manifest=expected, scenarios=results)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--before', type=Path, required=True)
    parser.add_argument('--after', type=Path)
    parser.add_argument('--old-journal', type=Path)
    parser.add_argument('--work', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--case', choices=('extract-512', 'resume-1536'), action='append')
    parser.add_argument('--rounds', type=int, default=5)
    parser.add_argument('--recovery-only', action='store_true')
    args = parser.parse_args()
    if args.rounds < 1 or args.recovery_only and not args.after:
        parser.error('Use at least one round and supply --after for recovery')
    work = args.work.resolve(strict=True)
    binaries = {'before': args.before.resolve(strict=True)}
    if args.after:
        binaries['after'] = args.after.resolve(strict=True)
    volume = storage(work)
    free = shutil.disk_usage(work).free
    if volume != dict(filesystem='NTFS', fixed=True) or free < 1024**3:
        raise ValueError('A fixed NTFS volume with at least 1 GiB free is required')
    report = dict(binaries={key: file_record(value) for key, value in binaries.items()},
                  free_bytes_at_start=free, volume=volume, seed=SEED,
                  target_sample_interval_seconds=SAMPLE_SECONDS)
    with args.output.open('x', encoding='utf-8') as output, tempfile.TemporaryDirectory(
            dir=work, prefix='p08-') as scratch:
        root = Path(scratch)
        if args.recovery_only:
            old = args.old_journal.resolve(strict=True) if args.old_journal else None
            report['recovery'] = recovery(binaries['after'], binaries['before'], old, root)
        else:
            rows = []
            for case in args.case or ('extract-512', 'resume-1536'):
                if case == 'extract-512':
                    source, expected = fixture('small-files', root / case)
                else:
                    (root / case).mkdir()
                    entries = [(f'group-{i // 64}/data-{i:04}.bin', 4096) for i in range(1536)]
                    source, expected = generated_zip(root / case, entries, zipfile.ZIP_STORED)
                for number in range(1, args.rounds + 1):
                    order = list(binaries.items())
                    if number % 2 == 0:
                        order.reverse()
                    for build, binary in order:
                        row = trial(binary, root, source, expected, build, case, number)
                        rows.append(row)
                        print(f'{case} {number} {build} {row["seconds"]:.3f}s', flush=True)
            report.update(trials=rows, summary=summarize(rows, binaries))
        json.dump(report, output, indent=2)
        output.write('\n')


if __name__ == '__main__':
    main()
