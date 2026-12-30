"""Isolate NTFS journal growth from payload allocation before every P24 cut."""
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading

from p02_benchmark import MIB, commands, file_record, shared_allocation, storage, verify_output, zip_fixture
from p03_profile import environment, verified_status


def probe(binary, directory):
    (source,), expected, _ = zip_fixture('small-files', directory)
    record = file_record(source)
    initial = shared_allocation(source)
    _, cmd = commands('arcsafe', 'max-space', 'small-files', source.name, None)
    journal = directory / 'job.journal'
    files = list(reversed(expected))
    output = directory / 'out'
    growth = []
    payload = 0
    peak = 0
    with subprocess.Popen([binary, *cmd, '--checkpoint-stdio'], cwd=directory,
                          env=environment(False), stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as child:
        timer = threading.Timer(180, child.kill)
        timer.start()
        try:
            count = 0
            for line in child.stdout:
                if not line.startswith(b'CHECKPOINT '):
                    continue
                if line.strip().endswith(b' BeforeTruncate'):
                    size = shared_allocation(output / files[count])
                    if size != 4096:
                        raise ValueError('Unexpected output allocation')
                    payload += size
                    count += 1
                    log = shared_allocation(journal)
                    if not growth or log != growth[-1][1]:
                        growth.append((count, log, journal.stat().st_size))
                    peak = max(peak, payload + shared_allocation(source) + log - initial)
                child.stdin.write(b'continue\n')
                child.stdin.flush()
            if child.wait(timeout=15) or count != len(expected):
                raise ValueError('Incomplete probe')
        finally:
            timer.cancel()
            if child.poll() is None:
                child.kill()
    verify_output(output, expected)
    verified_status(binary, directory)
    return dict(archive=record, verified=count, payload=payload, growth=growth,
                peak=peak, final_length=journal.stat().st_size, final=shared_allocation(journal))


def main():
    root = Path('target/p24').resolve(strict=True)
    if storage(root) != dict(filesystem='NTFS', fixed=True) or shutil.disk_usage(root).free < 4096 * MIB:
        raise ValueError('Need fixed NTFS and 4 GiB headroom')
    builds = [root.parent / 'p22/p22.exe', root / 'p24.exe']
    with (root / 'growth.jsonl').open('x', encoding='utf8') as stream:
        print(json.dumps(dict(builds=[file_record(p) for p in builds])), file=stream, flush=True)
        for pair in range(5):
            for i in ([1, 0] if pair % 2 else [0, 1]):
                with tempfile.TemporaryDirectory(dir=root) as tmp:
                    row = probe(builds[i], Path(tmp))
                    print(json.dumps(dict(pair=pair, build=i, **row)), file=stream, flush=True)
                    print(pair, i, row['peak'], row['final'], flush=True)


if __name__ == '__main__':
    main()
