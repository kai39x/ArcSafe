"""P20 NTFS reserve and recovery checks on generated archives only."""
import argparse
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading
import zipfile

from p02_benchmark import KEEP_FREE, MIB, commands, file_record, storage, verify_output, zip_fixture
from p03_profile import (
    environment, extract_options, generated_zip, invoke, load_report, stop_at, verified_status,
)


def pressure(binary, args, folder, reserve):
    # Set a large *logical* reserve and use only 96 MiB on a roomy device.
    with tempfile.TemporaryFile(dir=folder) as errors, tempfile.TemporaryFile(dir=folder) as filler:
        with subprocess.Popen([binary, *args, '--checkpoint-stdio'], cwd=folder,
                              env=environment(True), stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=errors) as child:
            watchdog = threading.Timer(120, child.kill)
            watchdog.start()
            free = None
            try:
                for line in child.stdout:
                    if not line.startswith(b'CHECKPOINT '):
                        continue
                    if line.strip() == b'CHECKPOINT 1 StageWriting' and free is None:
                        block = bytes(MIB)
                        for _ in range(96):
                            filler.write(block)
                        filler.flush()
                        free = shutil.disk_usage(folder).free
                    child.stdin.write(b'continue\n')
                    child.stdin.flush()
                code = child.wait(timeout=15)
            finally:
                watchdog.cancel()
                if child.poll() is None:
                    child.kill()
        errors.seek(0)
        error = errors.read()
        if code != 3 or b'Cannot keep ' not in error or free is None or free >= reserve:
            raise ValueError((code, free, reserve, error[-500:]))
        stages = load_report(folder / 'timings.json', success=False)['stages']
        if stages['stage_write']['calls'] != 1 or 'publication' in stages:
            raise ValueError('A second write or publication passed the guard')
        return dict(exit=code, free=free, reserve=reserve, written=stages['stage_write']['bytes'])


def check(writer, reader, folder, point):
    archive, expected = generated_zip(folder, [('one.bin', 2 * MIB), ('two.bin', 2 * MIB)],
                                      zipfile.ZIP_STORED)
    original = file_record(archive)
    options = extract_options(archive, 'max-space', 1, ['--eof-only'])
    cmd = ['extract', *options, '--yes']
    if point == 'pressure':
        reserve = shutil.disk_usage(folder).free - 64 * MIB
        cmd[cmd.index('--keep-free') + 1] = str(reserve)
        stopped = pressure(writer, cmd, folder, reserve)
    else:
        stopped = stop_at(writer, cmd, folder, point, measured=False, kill=True)
    retained = file_record(archive)
    if not stopped['exit'] or (retained != original) != (point == 'Truncated'):
        raise ValueError('Unexpected source state')
    journal = folder / 'job.journal'
    before = file_record(journal)
    invoke(reader, ['resume', journal.name], folder, expected_exit=1)
    if file_record(journal) != before or file_record(archive) != retained:
        raise ValueError('Refusal without consent changed the source or journal')
    invoke(reader, ['resume', journal.name, '--yes'], folder)
    verify_output(folder / 'out', expected)
    verified_status(reader, folder)
    return dict(point=point, stop=stopped, retained=retained, verified=len(expected),
                final=file_record(archive))


def headroom(binary, folder, case, mode):
    # Probe either side of the reported floor without filling the disk.
    (archive,), expected, _ = zip_fixture(case, folder)
    original = file_record(archive)
    plan, extract = commands('arcsafe', mode, case, archive.name)
    _, stdout, _ = invoke(binary, plan, folder)
    peak = next(int(line.split(': ')[1]) for line in stdout.splitlines()
                if line.startswith('Estimated peak additional bytes: '))
    above = peak - KEEP_FREE
    if not 4 * MIB < above < 256 * MIB:
        raise ValueError(f'Unexpected planning floor {above}')
    rows = []
    for delta in (-4 * MIB, 4 * MIB):
        budget = above + delta
        reserve = shutil.disk_usage(folder).free - budget
        extract[extract.index('--keep-free') + 1] = str(reserve)
        result = subprocess.run([binary, *extract], cwd=folder, env=environment(False),
                                capture_output=True, timeout=120)
        if delta < 0:
            if (result.returncode != 3 or b'Insufficient free space' not in result.stderr + result.stdout
                    or file_record(archive) != original or (folder / 'job.journal').exists()
                    or (folder / 'out').exists()):
                raise ValueError((result.returncode, result.stdout[-400:], result.stderr[-400:]))
        else:
            if result.returncode or shutil.disk_usage(folder).free < reserve:
                raise ValueError((result.returncode, result.stderr[-400:]))
            if mode == 'safe' and file_record(archive) != original:
                raise ValueError('Safe changed the source')
            verify_output(folder / 'out', expected)
            verified_status(binary, folder)
        rows.append(dict(budget=budget, exit=result.returncode))
    return dict(case=case, mode=mode, above=above, trials=rows)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('output', type=Path)
    parser.add_argument('baseline', type=Path)
    parser.add_argument('candidate', type=Path)
    args = parser.parse_args()
    root = args.output.resolve().parent
    if storage(root) != dict(filesystem='NTFS', fixed=True) or shutil.disk_usage(root).free < 4096 * MIB:
        raise RuntimeError('Need local NTFS with 4 GiB headroom')
    results = []
    limits = {}
    for name, binary in [('baseline', args.baseline), ('candidate', args.candidate)]:
        for point in ('pressure', 'StageWriting', 'StageSynced', 'BeforeTruncate', 'Truncated'):
            with tempfile.TemporaryDirectory(dir=root) as scratch:
                row = check(binary.resolve(), args.candidate.resolve(), Path(scratch), point)
                results.append(dict(writer=name, **row))
                print(name, point, row['stop']['exit'], flush=True)
        limits[name] = []
        for case, mode in [('stored', 'safe'), ('deflate', 'safe'), ('deflate', 'max-space')]:
            with tempfile.TemporaryDirectory(dir=root) as scratch:
                row = headroom(binary.resolve(), Path(scratch), case, mode)
                limits[name].append(row)
                print(name, case, mode, row['above'], flush=True)
    if limits['baseline'] != limits['candidate']:
        raise ValueError('The reserve decisions differ')
    if len({row['final']['sha256'] for row in results}) != 1:
        raise ValueError('Recovery changed the retained bytes')
    with args.output.open('x', encoding='utf-8') as out:
        json.dump(dict(recoveries=results, limits=limits), out, indent=2)


if __name__ == '__main__':
    main()
