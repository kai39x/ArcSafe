"""P24: interrupt a private ZIP job at every CLI callback, including repeated frames."""
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading
import zipfile

from p02_benchmark import MIB, commands, file_record, storage, verify_output
from p03_profile import environment, generated_zip, invoke, verified_status
from p20_recovery import check, headroom

FRAME = ['JournalBeforeWrite', 'JournalMidWrite', 'JournalBeforeSync', 'JournalAfterSync']
MEMBER = ['StageSynced', *FRAME, 'Staged', 'Renamed', 'DirectoriesSynced', *FRAME,
          'Published', 'BeforeTruncate', 'Truncated', 'BeforeAllocation', 'CutSynced',
          *FRAME, 'CutRecorded']
POINTS = (['JournalCreated', 'StageWriting'] + MEMBER + MEMBER + FRAME + ['Done'])
RESUME = ['resume', 'job.journal']


def interrupt(binary, folder, cmd, index):
    with subprocess.Popen([binary, *cmd, '--checkpoint-stdio'], cwd=folder, env=environment(False),
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.DEVNULL) as child:
        timer = threading.Timer(60, child.kill)
        timer.start()
        try:
            cut = 1
            for i, line in enumerate(child.stdout):
                if line.split() != [b'CHECKPOINT', str(cut).encode(), POINTS[i].encode()]:
                    raise ValueError((i, line, POINTS[i]))
                if i == index:
                    child.kill()
                    if child.wait(timeout=10) == 0:
                        raise ValueError('Expected termination')
                    return
                child.stdin.write(b'continue\n')
                child.stdin.flush()
                cut += POINTS[i] == 'CutRecorded'
            raise ValueError(f'Exited before checkpoint {index}')
        finally:
            timer.cancel()
            if child.poll() is None:
                child.kill()


def replay(writer, reader, folder, index, change=None):
    # Reverse order. The larger member also exposes StageWriting after the first buffer.
    source, expected = generated_zip(folder, [('a/x.bin', 4096), ('b/y.bin', 256 * 1024)],
                                     zipfile.ZIP_STORED)
    with zipfile.ZipFile(source) as bundle:
        members = list(reversed(bundle.infolist()))
    before = source.read_bytes()
    cmd = commands('arcsafe', 'max-space', 'small-files', source.name, None)[1]
    interrupt(writer, folder, cmd, index)
    cuts = POINTS[:index+1].count('Truncated')
    end = members[cuts-1].header_offset if cuts else len(before)
    if source.read_bytes() != before[:end]:
        raise ValueError('Wrong retained prefix')
    output = folder / 'out'
    for member in members[:cuts]:
        if file_record(output / member.filename) != expected[member.filename]:
            raise ValueError('Released bytes have no matching output')
    log = folder / 'job.journal'
    saved = log.read_bytes()
    if change:
        path = source if change == 'source' else output / members[0].filename
        data = path.read_bytes()
        damaged = data[:-1] + bytes([data[-1] ^ 1])
        path.write_bytes(damaged)
        _, stdout, stderr = invoke(reader, [*RESUME, '--yes'], folder, expected_exit=1)
        if (not (stdout + stderr).strip() or path.read_bytes() != damaged
                or log.read_bytes() != saved or (path != source and source.read_bytes() != before[:end])):
            raise ValueError('Unsafe refusal')
        path.write_bytes(data)
    invoke(reader, RESUME, folder, expected_exit=1)
    if log.read_bytes() != saved or source.read_bytes() != before[:end]:
        raise ValueError('Changed state without consent')
    invoke(reader, [*RESUME, '--yes'], folder)
    verify_output(output, expected)
    verified_status(reader, folder)
    if source.stat().st_size:
        raise ValueError('Expected full release')
    return dict(index=index, point=POINTS[index], prefix=end, checked=cuts,
                refused_change=change, verified=len(expected))


def between_files(binary, folder):
    # Change available bytes only after a durable cut. Leave the physical volume roomy.
    source, expected = generated_zip(folder, [('first', 4096), ('last', 4096)], zipfile.ZIP_STORED)
    with zipfile.ZipFile(source) as archive:
        prefix = source.read_bytes()[:archive.getinfo('last').header_offset]
    free = shutil.disk_usage(folder).free
    if free < 4096 * MIB:
        raise ValueError('Need 4 GiB headroom')
    reserve = free - 64 * MIB
    cmd = commands('arcsafe', 'max-space', 'small-files', source.name, reserve)[1]
    with tempfile.TemporaryFile(dir=folder) as filler, tempfile.TemporaryFile(dir=folder) as errors:
        with subprocess.Popen([binary, *cmd, '--checkpoint-stdio'], cwd=folder, env=environment(False),
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=errors) as child:
            timer = threading.Timer(60, child.kill)
            timer.start()
            available = None
            try:
                for line in child.stdout:
                    if not line.startswith(b'CHECKPOINT '):
                        continue
                    if available is not None:
                        raise ValueError('Unexpected checkpoint after pressure')
                    if line.strip() == b'CHECKPOINT 1 CutRecorded':
                        block = bytes(MIB)
                        for _ in range(96):
                            filler.write(block)
                        filler.flush()
                        available = shutil.disk_usage(folder).free
                    child.stdin.write(b'continue\n')
                    child.stdin.flush()
                code = child.wait(timeout=15)
            finally:
                timer.cancel()
                if child.poll() is None:
                    child.kill()
        errors.seek(0)
        log = errors.read()
        if (code != 3 or available is None or available >= reserve
                or b'Insufficient free space for' not in log):
            raise ValueError((code, available, reserve, log[-300:]))
    if (source.read_bytes() != prefix or (folder / 'out/first').exists()
            or file_record(folder / 'out/last') != expected['last']):
        raise ValueError('Unexpected state at capacity stop')
    _, text, _ = invoke(binary, ['status', 'job.journal', '--verify-json'], folder)
    state = json.loads(text)
    if state['completed'] != 1 or state['done']:
        raise ValueError('Expected a single completed member')
    invoke(binary, [*RESUME, '--yes'], folder)
    verified_status(binary, folder)
    verify_output(folder / 'out', expected)
    return dict(exit=code, reserve=reserve, available=available, prefix=len(prefix), verified=2)


def main():
    root = Path('target/p24').resolve(strict=True)
    if storage(root) != dict(filesystem='NTFS', fixed=True) or shutil.disk_usage(root).free < 4096*MIB:
        raise ValueError('Need 4 GiB on fixed NTFS')
    base, trial = root.parent / 'p22/p22.exe', root / 'p24.exe'
    old = Path('lab/performance/baselines/p20/arcsafe.exe').resolve(strict=True)
    with (root / 'recovery.jsonl').open('x', encoding='utf-8') as out:
        def save(**row):
            print(json.dumps(row), file=out, flush=True)

        save(builds=[file_record(p) for p in (old, base, trial)])
        cut = POINTS.index('CutRecorded')
        cases = [(trial, trial, i, None) for i in range(len(POINTS))]
        cases += [(trial, trial, cut, 'source'), (trial, trial, cut, 'output'),
                  (trial, trial, POINTS.index('BeforeTruncate'), 'output'),
                  (old, trial, cut, None), (base, trial, cut, None), (trial, base, cut, None)]
        for writer, reader, i, change in cases:
            with tempfile.TemporaryDirectory(dir=root) as scratch:
                row = replay(writer, reader, Path(scratch), i, change)
                save(writer=writer.name, reader=reader.name, **row)
        print('Verified replays', len(cases), flush=True)
        limits = []
        for binary in (base, trial):
            with tempfile.TemporaryDirectory(dir=root) as scratch:
                save(build=binary.name, between=between_files(binary, Path(scratch)))
            with tempfile.TemporaryDirectory(dir=root) as scratch:
                save(build=binary.name, pressure=check(binary, trial, Path(scratch), 'pressure'))
            with tempfile.TemporaryDirectory(dir=root) as scratch:
                result = headroom(binary, Path(scratch), 'small-files', 'max-space')
                save(build=binary.name, headroom=result)
                limits.append(result)
        if limits[0] != limits[1]:
            raise ValueError('Different planning limits')


if __name__ == '__main__':
    main()
