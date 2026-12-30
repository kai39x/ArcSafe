"""Non-timed NTFS check for P21. Run from root using the two local CLI builds."""
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading

from p02_benchmark import MIB, commands, file_record, storage, verify_output, work_allocation, zip_fixture
from p03_profile import environment, verified_status


def probe(binary, root, source, expected, command):
    with tempfile.TemporaryDirectory(dir=root) as scratch:
        directory = Path(scratch)
        private = directory / source.name
        shutil.copyfile(source, private)
        if file_record(source) != file_record(private):
            raise ValueError('Copy differs')
        initial = work_allocation(directory)
        observations = []
        with subprocess.Popen([binary, *command, '--checkpoint-stdio'], cwd=directory,
                              env=environment(False), stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as child:
            timer = threading.Timer(240, child.kill)
            timer.start()
            try:
                for line in child.stdout:
                    if not line.startswith(b'CHECKPOINT '):
                        continue
                    point = line.decode('ascii').split()[-1]
                    if point in ('StageSynced', 'BeforeTruncate', 'BeforeHole'):
                        observations.append((point, work_allocation(directory) - initial))
                    child.stdin.write(b'continue\n')
                    child.stdin.flush()
                if child.wait(timeout=15):
                    raise ValueError('Checkpoint run failed')
            finally:
                timer.cancel()
                if child.poll() is None:
                    child.kill()
        if [s for s, _ in observations] != ['StageSynced', 'BeforeTruncate'] * len(expected):
            raise ValueError('Unexpected checkpoints')
        verify_output(directory / 'out', expected)
        verified_status(binary, directory)
        return observations


def main():
    root = Path('target/p21').resolve()
    compare(root, [root.parent / 'p20/candidate.exe', root / 'p21.exe'])


def compare(root, builds):
    if storage(root) != dict(filesystem='NTFS', fixed=True) or shutil.disk_usage(root).free < 4096 * MIB:
        raise RuntimeError('Need fixed NTFS and 4 GiB headroom')
    with (root / 'boundaries.jsonl').open('x', encoding='utf-8') as output:
        print(json.dumps(dict(builds=[file_record(b) for b in builds])), file=output, flush=True)
        for case, pairs in [('deflate', 3), ('small-files', 1)]:
            with tempfile.TemporaryDirectory(dir=root) as scratch:
                (source,), expected, _ = zip_fixture(case, Path(scratch))
                _, cmd = commands('arcsafe', 'max-space', case, source.name, None)
                for pair in range(pairs):
                    for i in ([1, 0] if pair % 2 else [0, 1]):
                        samples = probe(builds[i], root, source, expected, cmd)
                        peak = max(value for _, value in samples)
                        print(case, pair, i, len(samples), peak, flush=True)
                        print(json.dumps(dict(case=case, archive=file_record(source), pair=pair,
                                              build=i, peak=peak, samples=samples)),
                              file=output, flush=True)


if __name__ == '__main__':
    main()
