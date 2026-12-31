"""Safe cross-version interruption, queue worker and NTFS allocation checks for P22."""
import argparse
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading

from p02_benchmark import KEEP_FREE, MIB, commands, file_record, shared_allocation, storage, verify_output
from p03_profile import environment, invoke
from p20_recovery import headroom
from p22_safe import fixture


def checkpoint(binary, folder, journal='job.journal'):
    _, stdout, _ = invoke(binary, ['status', journal, '--verify-json'], folder)
    state = json.loads(stdout)
    _, text, _ = invoke(binary, ['status', journal], folder)
    if 'Mode: safe' not in text.splitlines():
        raise ValueError('Expected concrete Safe mode')
    if 'Recorded logical bytes released: 0' not in text.splitlines():
        raise ValueError('Unexpected release')
    return state


def cross_version(writer, reader, folder):
    source, expected = fixture(folder, 64, True)
    original = source.read_bytes()
    cmd = commands('arcsafe', 'safe', 'deep', source.name, None)[1]
    with subprocess.Popen([writer, *cmd], cwd=folder, env=environment(False),
                          stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                          stderr=subprocess.PIPE) as child:
        timer = threading.Timer(60, child.kill)
        timer.start()
        try:
            for line in child.stderr:
                if line.startswith(b'[2/64]'):
                    child.kill()
                    break
            else:
                raise ValueError('Did not reach second file')
            if not child.wait(timeout=15):
                raise ValueError('Expected interrupted extraction')
        finally:
            timer.cancel()
            if child.poll() is None:
                child.kill()
    state = checkpoint(reader, folder)
    if state['done'] or not state['completed'] or source.read_bytes() != original:
        raise ValueError('Invalid interruption')
    first = folder / 'out' / next(iter(expected))
    data = first.read_bytes()
    changed = bytes([data[0] ^ 1]) + data[1:]
    first.write_bytes(changed)
    journal = folder / 'job.journal'
    before = journal.read_bytes()
    _, stdout, stderr = invoke(reader, ['resume', journal.name], folder, expected_exit=1)
    if ('Output checksum differs' not in stdout + stderr or first.read_bytes() != changed
            or journal.read_bytes() != before or source.read_bytes() != original):
        raise ValueError('Unsafe resume after modification')
    first.write_bytes(data)
    invoke(reader, ['resume', journal.name], folder)
    verify_output(folder / 'out', expected)
    if not checkpoint(reader, folder)['done'] or source.read_bytes() != original:
        raise ValueError('Resume failed')
    return dict(interrupted=state, refusal=1, verified=len(expected), archive=file_record(source))


def queue(cli, gui, folder):
    archive, expected = fixture(folder, 512, False)
    original = archive.read_bytes()
    job = dict(archive=str(archive), output=str(folder / 'out'), mode='Safe', state='Waiting',
               reserve_bytes=KEEP_FREE, use_saved=False)
    limits = dict(cpu_percent=0, memory_mib=0, read_mib=2, write_mib=2)
    start = json.dumps(dict(job=job, limits=limits)).encode() + b'\n'
    runs = []
    for pause in (True, False):
        with subprocess.Popen([gui, '--queue-worker'], cwd=folder, env=environment(False),
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              creationflags=subprocess.CREATE_NO_WINDOW) as child:
            timer = threading.Timer(120, child.kill)
            timer.start()
            try:
                child.stdin.write(start)
                child.stdin.flush()
                progress = []
                finished = None
                for line in child.stdout:
                    msg = json.loads(line)
                    if 'Progress' in msg:
                        progress.append(msg['Progress'])
                        if pause and len(progress) == 3:
                            child.stdin.write(b'pause\n')
                            child.stdin.flush()
                    elif 'Finished' in msg:
                        finished = msg['Finished']
                if child.wait(timeout=15) or finished != ('Paused' if pause else 'Complete'):
                    raise ValueError(f'Unexpected worker state: {finished}')
            finally:
                timer.cancel()
                if child.poll() is None:
                    child.kill()
        state = checkpoint(cli, folder, 'out.arcsafe-journal')
        if state['done'] == pause or not state['completed'] or archive.read_bytes() != original:
            raise ValueError('Unexpected queue checkpoint')
        runs.append(dict(result=finished, progress=len(progress), state=state))
    verify_output(folder / 'out', expected)
    return dict(runs=runs, verified=len(expected), archive=file_record(archive), limits=limits)


def allocation(binary, folder, reserve, mode):
    archive, expected = fixture(folder, 512, False)
    original = archive.read_bytes()
    cmd = commands('arcsafe', mode, 'flat', archive.name, reserve)[1]
    journal = folder / 'job.journal'
    observed = []
    with subprocess.Popen([binary, *cmd], cwd=folder, env=environment(False),
                          stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                          stderr=subprocess.PIPE) as child:
        timer = threading.Timer(120, child.kill)
        timer.start()
        try:
            for line in child.stderr:
                if line.startswith(b'[') and b'/512]' in line:
                    observed.append(shared_allocation(journal))
            if child.wait(timeout=15):
                raise ValueError('Allocation probe failed')
        finally:
            timer.cancel()
            if child.poll() is None:
                child.kill()
    if len(observed) != 512 or not checkpoint(binary, folder)['done']:
        raise ValueError('Incomplete file observations')
    verify_output(folder / 'out', expected)
    if archive.read_bytes() != original:
        raise ValueError('Source changed')
    payload = sum(shared_allocation(folder / 'out' / name) for name in expected)
    return dict(verified=len(expected), archive=file_record(archive), payload=payload,
                journal_max=max(observed), journal_final=shared_allocation(journal),
                journal_bytes=journal.stat().st_size, samples=len(observed),
                changes=[(i+1, n) for i, n in enumerate(observed) if not i or n != observed[i-1]])


def main():
    p = argparse.ArgumentParser()
    p.add_argument('output', type=Path)
    p.add_argument('checks', nargs='+', choices=['resume', 'queue', 'allocation', 'headroom'])
    args = p.parse_args()
    root = args.output.resolve().parent
    if storage(root) != dict(filesystem='NTFS', fixed=True) or shutil.disk_usage(root).free < 4096 * MIB:
        raise RuntimeError('Need local NTFS with 4 GiB headroom')
    builds = {key: Path(path).resolve() for key, path in {
        'original': 'lab/performance/baselines/p20/arcsafe.exe', 'p21': 'target/p21/p21.exe',
        'p22': 'target/p22/p22.exe'}.items()}
    if 'queue' in args.checks:
        builds['gui'] = Path('target/release/arcsafe-gui.exe').resolve()
    with args.output.open('x', encoding='utf8') as out:
        def save(row):
            print(json.dumps(row), file=out, flush=True)

        save(dict(builds={k: file_record(v) for k, v in builds.items()}))
        for check in args.checks:
            if check == 'resume':
                for a, b in [('original', 'p22'), ('p21', 'p22'), ('p22', 'p21')]:
                    with tempfile.TemporaryDirectory(dir=root) as folder:
                        save(dict(check=check, writer=a, reader=b,
                                  **cross_version(builds[a], builds[b], Path(folder))))
            elif check == 'queue':
                with tempfile.TemporaryDirectory(dir=root) as folder:
                    save(dict(check=check, **queue(builds['p22'], builds['gui'], Path(folder))))
            elif check == 'headroom':
                for key in ['p21', 'p22']:
                    with tempfile.TemporaryDirectory(dir=root) as folder:
                        save(dict(check=check, build=key,
                                  **headroom(builds[key], Path(folder), 'small-files', 'safe')))
            else:
                for mode, reserve in [('safe', None), ('safe', KEEP_FREE), ('smart', None)]:
                    for key in ['p21', 'p22']:
                        with tempfile.TemporaryDirectory(dir=root) as folder:
                            save(dict(check=check, mode=mode, reserve=reserve, build=key,
                                      **allocation(builds[key], Path(folder), reserve, mode)))
            print(check, 'ok', flush=True)


if __name__ == '__main__':
    main()
