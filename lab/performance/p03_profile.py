"""Run paired ArcSafe timing trials and checkpoint checks on disposable NTFS ZIPs."""

import argparse
import json
import os
from pathlib import Path
import random
import shutil
import statistics
import subprocess
import tempfile
import threading
import time
import zipfile

from p02_benchmark import (
    KEEP_FREE, MIB, SEED, file_record, shared_allocation, storage, verify_output,
    write_payload, zip_fixture,
)


CASES = {
    'stored': ('stored', 'safe', 1, []),
    'large-deflate-stream': ('large-deflate', 'max-space', 1, ['--stream=16']),
    'deflate-serial': ('deflate', 'safe', 1, []),
    'deflate-parallel': ('deflate', 'safe', 4, []),
    'small-files': ('small-files', 'max-space', 1, ['--eof-only']),
}


def generated_zip(folder, entries, method):
    archive = folder / 'sample.zip'
    rng = random.Random(SEED)
    expected = {}
    with zipfile.ZipFile(archive, 'x') as bundle:
        for name, size in entries:
            info = zipfile.ZipInfo(name)
            info.file_size = size
            info.compress_type = method
            with bundle.open(info, 'w') as stream:
                expected[name] = write_payload(stream, size, rng, method == zipfile.ZIP_DEFLATED)
    return archive, expected


def fixture(name, folder):
    folder.mkdir()
    if name == 'large-deflate':
        return generated_zip(folder, [('payload.bin', 96 * MIB)], zipfile.ZIP_DEFLATED)
    parts, expected, _ = zip_fixture(name, folder)
    return parts[0], expected


def environment(measured, report='timings.json'):
    env = dict(os.environ)
    env.pop('ARCSAFE_TIMINGS', None)
    if measured:
        env['ARCSAFE_TIMINGS'] = report
    return env


def invoke(binary, args, folder, measured=False, report='timings.json', expected_exit=0):
    env = environment(measured, report)
    started = time.perf_counter()
    process = subprocess.run([binary, *args], cwd=folder, env=env, capture_output=True, timeout=240)
    seconds = time.perf_counter() - started
    stdout = process.stdout.decode('utf-8', errors='replace')
    stderr = process.stderr.decode('utf-8', errors='replace')
    if process.returncode != expected_exit:
        log = (stdout + stderr).replace(str(folder), '<trial>')
        raise RuntimeError(f'{args} exited {process.returncode}, expected {expected_exit}: {log}')
    return seconds, stdout, stderr


def load_report(path, success=True):
    report = json.loads(path.read_text(encoding='utf-8'))
    if report['command_succeeded'] != success:
        raise ValueError('The optional timing report changed the command outcome')
    timing = report['timings']
    accounted = sum(value['exclusive_ns'] for value in timing['stages'].values())
    if timing['schema'] != 1 or not 0 < accounted <= timing['wall_ns']:
        raise ValueError('Invalid exclusive or wall time')
    return timing


def verified_status(binary, folder):
    _, stdout, _ = invoke(binary, ['status', 'job.journal', '--verify-json'], folder)
    state = json.loads(stdout)
    if not state['done']:
        raise ValueError('Extraction did not finish')
    return state


def extract_options(archive, mode, workers, extra):
    return [archive.name, '-o', 'out', '--mode', mode, '--journal', 'job.journal',
            '--keep-free', str(KEEP_FREE), '--workers', str(workers), *extra]


def trial(binary, root, archive, expected, mode, workers, extra, measured, preflight):
    with tempfile.TemporaryDirectory(dir=root, prefix='trial-') as scratch:
        folder = Path(scratch)
        source = folder / archive.name
        shutil.copyfile(archive, source)
        before = file_record(source)
        allocated = shared_allocation(source)
        options = extract_options(source, mode, workers, extra)
        row = dict(measured=measured, source_before=before, args=['extract', *options])
        if mode == 'max-space':
            row['args'].append('--yes')
        if preflight:
            plan_args = ['plan', *options]
            seconds, stdout, _ = invoke(binary, plan_args, folder, True, 'plan.json')
            if 'Refused:' in stdout or file_record(source) != before:
                raise ValueError('Standalone preflight was refused or changed the source')
            row['standalone_preflight'] = dict(
                args=plan_args, wall_seconds=seconds, timing=load_report(folder / 'plan.json'),
            )
        elapsed, stdout, _ = invoke(binary, row['args'], folder, measured)
        row['extract_seconds'] = elapsed
        row['stdout'] = stdout.replace(str(folder), '<trial>')
        row['source_after'] = file_record(source)
        row['source_allocation_released'] = allocated - shared_allocation(source)
        if mode == 'safe' and row['source_after'] != before:
            raise ValueError('Safe changed the source')
        if mode == 'max-space' and row['source_allocation_released'] <= 0:
            raise ValueError('Max-Space did not free source allocation')
        verify_output(folder / 'out', expected)
        row['verified_entries'] = len(expected)
        row['verified_checkpoint'] = verified_status(binary, folder)
        report = folder / 'timings.json'
        if measured:
            timing = load_report(report)
            if (timing['counters'].get('published_entries') != len(expected)
                    or not timing['first_publish_ns']
                    or not timing['stages'].get('execution_preflight')):
                raise ValueError('The report omitted publication or preflight')
            row['timing'] = timing
        elif report.exists():
            raise ValueError('Profiling was enabled without opt-in')
        return row


def stop_at(binary, args, folder, point, measured, kill):
    with subprocess.Popen([binary, *args, '--checkpoint-stdio'], cwd=folder,
                          env=environment(measured), stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as child:
        watchdog = threading.Timer(120, child.kill)
        watchdog.start()
        checkpoints = []
        try:
            for line in child.stdout:
                checkpoint = line.decode('ascii').strip()
                checkpoints.append(checkpoint)
                if checkpoint == f'CHECKPOINT 1 {point}':
                    if kill:
                        child.kill()
                    else:
                        child.stdin.write(b'stop\n')
                        child.stdin.flush()
                    break
                child.stdin.write(b'continue\n')
                child.stdin.flush()
            else:
                raise ValueError(f'Child exited before {point}')
            return dict(exit=child.wait(timeout=15), checkpoints=checkpoints)
        finally:
            watchdog.cancel()
            if child.poll() is None:
                child.kill()


def recovery(binary, root):
    folder = root / 'recovery-fixture'
    folder.mkdir()
    archive, expected = generated_zip(folder, [('one.bin', 2 * MIB), ('two.bin', MIB)], zipfile.ZIP_STORED)
    outcomes = []
    for point, kill in (('BeforeTruncate', False), ('Truncated', True)):
        paired = []
        for measured in (False, True):
            with tempfile.TemporaryDirectory(dir=root, prefix='recovery-') as scratch:
                folder = Path(scratch)
                source = folder / archive.name
                shutil.copyfile(archive, source)
                args = ['extract', *extract_options(source, 'max-space', 1, ['--eof-only']), '--yes']
                stopped = stop_at(binary, args, folder, point, measured, kill)
                retained = file_record(source)
                if not stopped['exit'] or (retained == file_record(archive)) == kill:
                    raise ValueError('Unexpected interruption behavior')
                if measured and not kill:
                    stopped['timing'] = load_report(folder / 'timings.json', success=False)
                invoke(binary, ['resume', 'job.journal'], folder, expected_exit=1)
                if retained != file_record(source):
                    raise ValueError('Resume without consent changed the source')
                resume = ['resume', 'job.journal', '--yes']
                invoke(binary, resume, folder, measured, 'resume.json')
                verify_output(folder / 'out', expected)
                outcome = dict(point=point, killed=kill, measured=measured, stop=stopped,
                               stopped_source=retained, resume=resume, final_source=file_record(source),
                               verified_checkpoint=verified_status(binary, folder))
                if measured:
                    outcome['resume_timing'] = load_report(folder / 'resume.json')
                paired.append(outcome)
        for field in ('stopped_source', 'final_source', 'verified_checkpoint'):
            if paired[0][field] != paired[1][field]:
                raise ValueError(f'Measuring changed {field} after {point}')
        if paired[0]['stop']['checkpoints'] != paired[1]['stop']['checkpoints']:
            raise ValueError('Measuring changed the checkpoint sequence')
        outcomes.extend(paired)
    return outcomes


def cli_contract(binary, root):
    folder = root / 'cli-contract'
    folder.mkdir()
    source, expected = generated_zip(folder, [('payload.bin', 4096)], zipfile.ZIP_STORED)
    before = file_record(source)
    args = ['plan', *extract_options(source, 'safe', 1, [])]
    def plan_fields(stdout):
        # Free space can change between invocations even outside the trial directory.
        return [line.partition(':')[0] if line.startswith('Free bytes:') else line
                for line in stdout.splitlines()]

    _, normal, _ = invoke(binary, args, folder)
    _, measured, _ = invoke(binary, args, folder, True)
    if plan_fields(normal) != plan_fields(measured):
        raise ValueError('Opt-in altered plan stdout')
    timing_file = folder / 'timings.json'
    original_report = timing_file.read_bytes()
    _, collision, stderr = invoke(binary, args, folder, True)
    if (plan_fields(normal) != plan_fields(collision) or timing_file.read_bytes() != original_report
            or 'could not be saved' not in stderr):
        raise ValueError('Creating a new timing file changed the command or overwrote a report')
    invoke(binary, ['extract', *args[1:]], folder)
    verify_output(folder / 'out', expected)
    state = verified_status(binary, folder)
    _, stdout, _ = invoke(binary, ['status', 'job.journal', '--verify-json'], folder, True, 'status.json')
    if json.loads(stdout) != state or (folder / 'status.json').exists() or before != file_record(source):
        raise ValueError('Verified checkpoint JSON or Safe source changed')
    return dict(plan_stdout_equal_except_available_space=True, existing_timing_file_preserved=True,
                checkpoint_json_equal=True, safe_source_preserved=True, verified_checkpoint=state)


def old_journal(binary, baseline, root):
    folder = root / 'old-journal'
    folder.mkdir()
    source, expected = generated_zip(folder, [('one.bin', 2 * MIB), ('two.bin', MIB)], zipfile.ZIP_STORED)
    before = file_record(source)
    args = ['extract', *extract_options(source, 'max-space', 1, ['--eof-only']), '--yes']
    interrupted = stop_at(baseline, args, folder, 'Truncated', measured=False, kill=True)
    retained = file_record(source)
    if not interrupted['exit'] or retained['bytes'] >= before['bytes']:
        raise ValueError('The baseline did not leave a journal after its first truncation')
    invoke(binary, ['resume', 'job.journal', '--yes'], folder, measured=True)
    verify_output(folder / 'out', expected)
    return dict(baseline=file_record(baseline), stopped=interrupted, stopped_source=retained,
                verified_checkpoint=verified_status(binary, folder),
                resume_timing=load_report(folder / 'timings.json'))


def summarize(rows):
    def distribution(values):
        return dict(median=statistics.median(values), minimum=min(values), maximum=max(values))

    off = [row['extract_seconds'] for row in rows if not row['measured']]
    on = [row['extract_seconds'] for row in rows if row['measured']]
    measured = [row['timing'] for row in rows if row['measured']]
    stages = sorted(set().union(*(sample['stages'] for sample in measured)))
    return dict(off_seconds=distribution(off), on_seconds=distribution(on),
                paired_percent=distribution([(b / a - 1) * 100 for a, b in zip(off, on)]),
                worker_decode_seconds=distribution([sample['worker_decode_ns'] / 1e9 for sample in measured]),
                exclusive_seconds={stage: distribution([
                    sample['stages'].get(stage, {}).get('exclusive_ns', 0) / 1e9 for sample in measured
                ]) for stage in stages})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--baseline', type=Path, help='Check resume with a journal created by this build')
    parser.add_argument('--work', type=Path, required=True, help='Existing directory on test NTFS')
    parser.add_argument('--output', type=Path, required=True, help='New JSON report path')
    parser.add_argument('--rounds', type=int, default=5)
    parser.add_argument('--case', action='append', choices=CASES)
    parser.add_argument('--checks-only', action='store_true')
    args = parser.parse_args()
    if args.rounds < 1 or args.output.exists():
        parser.error('Round count must be positive and the report path must be new')
    binary, work = args.binary.resolve(strict=True), args.work.resolve(strict=True)
    disk = storage(work)
    free = shutil.disk_usage(work).free
    if disk != dict(filesystem='NTFS', fixed=True) or free < 2 * 1024**3:
        parser.error('Trials require at least 2 GiB available on local fixed NTFS')
    with tempfile.TemporaryDirectory(dir=work, prefix='p03-') as scratch:
        root = Path(scratch)
        _, version, _ = invoke(binary, ['version'], root)
        report = dict(version=version.strip(), binary=file_record(binary), storage=disk, free_bytes=free,
                      cache='normal OS cache; new source copy and SHA-256 before extraction',
                      seed=SEED, reserve_bytes=KEEP_FREE, rounds=args.rounds, cases={})
        fixtures = {}
        for case in [] if args.checks_only else (args.case or CASES):
            name, mode, workers, extra = CASES[case]
            if name not in fixtures:
                fixtures[name] = fixture(name, root / name)
            archive, expected = fixtures[name]
            rows = []
            for number in range(1, args.rounds + 1):
                order = (False, True) if number % 2 else (True, False)
                paired = [trial(binary, root, archive, expected, mode, workers, extra, measured,
                                preflight=(number == 1 and measured)) for measured in order]
                for field in ('stdout', 'source_after', 'verified_checkpoint'):
                    if paired[0][field] != paired[1][field]:
                        raise ValueError(f'{case}: measuring changed {field}')
                for row in paired:
                    row['round'] = number
                rows.extend(paired)
                print(f'{case} pair {number}/{args.rounds} verified', flush=True)
            report['cases'][case] = dict(mode=mode, workers=workers, expected=expected,
                                         rows=rows, summary=summarize(rows))
        report['cli_contract'] = cli_contract(binary, root)
        report['recovery'] = recovery(binary, root)
        if args.baseline:
            report['old_journal'] = old_journal(binary, args.baseline.resolve(strict=True), root)
    with args.output.open('x', encoding='utf-8') as output:
        json.dump(report, output, indent=2)
        output.write('\n')


if __name__ == '__main__':
    main()
