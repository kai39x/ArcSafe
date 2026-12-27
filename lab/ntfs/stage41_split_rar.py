"""Verify an actual parenthesized split RAR resumes after mid-file release."""

import argparse
import json
from pathlib import Path
import random
import re
import shutil
import subprocess
import tempfile

from adaptive import hash_file, status
from stage41_extreme import GIB, MIB, shared_allocation


def interrupt(cli, options, evidence):
    with (evidence / 'interrupted.txt').open('w', encoding='utf8') as log:
        with subprocess.Popen([cli, 'extract', *options, '--checkpoint-stdio'],
                              text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=log) as job:
            for line in job.stdout:
                if line.rstrip().endswith(' StreamChunkRecorded'):
                    job.kill()
                    job.wait(timeout=30)
                    return
                if line.startswith('CHECKPOINT '):
                    job.stdin.write('continue\n')
                    job.stdin.flush()
    raise RuntimeError((evidence / 'interrupted.txt').read_text(encoding='utf8'))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for option in ('cli', 'rar', 'work', 'evidence'):
        parser.add_argument('--' + option, type=Path, required=True)
    parser.add_argument('--resume-cli', type=Path)
    parser.add_argument('--payload-mib', type=int, default=5120)
    args = parser.parse_args()
    if args.payload_mib <= 512:
        parser.error('--payload-mib must exceed one 512 MiB volume')
    cli, rar = (path.resolve(strict=True) for path in (args.cli, args.rar))
    resume_cli = (args.resume_cli or cli).resolve(strict=True)
    evidence = args.evidence.resolve()
    evidence.mkdir(parents=True, exist_ok=False)
    assert shutil.disk_usage(args.work).free >= 3 * args.payload_mib * MIB + GIB
    with tempfile.TemporaryDirectory(prefix='phase41-rar-', dir=args.work.resolve(strict=True)) as scratch:
        root = Path(scratch)
        inputs = root / 'input'
        reference = root / 'reference'
        copies = root / 'copies'
        for place in (inputs, reference, copies):
            place.mkdir()
        payload = inputs / 'payload.bin'
        block = random.Random(41).randbytes(8 * MIB)
        with payload.open('wb') as stream:
            remaining = args.payload_mib * MIB
            while remaining:
                data = block[:remaining]
                stream.write(data)
                remaining -= len(data)
        expected = hash_file(payload)
        subprocess.run([rar, 'a', '-ma5', '-m0', '-s-', '-ep1', '-idq', '-v512m',
                        reference / 'Sample.rar', payload.name], cwd=inputs, check=True)
        parts = sorted(reference.glob('*.rar'), key=lambda p: int(re.search(r'part(\d+)', p.name)[1]))
        expected_parts = [hash_file(path) for path in parts]
        test = [Path(shutil.copyfile(source, copies / f'Sample ({n}).rar'))
                for n, source in enumerate(parts, 1)]
        assert [hash_file(path) for path in test] == expected_parts
        print('Created', len(test), 'disposable RAR parts', flush=True)
        original_allocation = sum(map(shared_allocation, test))
        output = root / 'output'
        journal = root / 'game.arcsafe-journal'
        reserve = shutil.disk_usage(root).free - 2 * GIB
        interrupt(cli, [test[-1], '-o', output, '--journal', journal, '--mode',
                        'max-space', '--keep-free', str(reserve), '--yes'], evidence)
        assert not (output / payload.name).exists()
        checkpoint = status(resume_cli, journal)
        remaining_allocation = sum(map(shared_allocation, test))
        assert checkpoint['recordedAllocatedRelease'] == original_allocation - remaining_allocation > 0
        assert 0 < checkpoint['streamOutputBytes'] < payload.stat().st_size
        print('Verified mid-file release of', original_allocation - remaining_allocation, 'bytes', flush=True)
        with (evidence / 'resume.txt').open('wb') as log:
            subprocess.run([resume_cli, 'resume', journal, '--yes'], stdout=log, stderr=subprocess.STDOUT, check=True)
        final = status(resume_cli, journal)
        assert final['done'] and final['completed'] == 1
        assert hash_file(output / payload.name) == expected
        assert test[0].exists() and not any(path.exists() for path in test[1:])
        assert [hash_file(path) for path in parts] == expected_parts
        result = {'result': 'PASS', 'binarySha256': hash_file(cli), 'parts': len(parts),
                  'resumeBinarySha256': hash_file(resume_cli),
                  'payloadBytes': payload.stat().st_size, 'outputSha256': expected,
                  'originalVolumeSha256': expected_parts, 'copiesDeleted': len(parts) - 1,
                  'firstCheckpoint': checkpoint, 'finalCheckpoint': final}
        (evidence / 'result.json').write_text(json.dumps(result, indent=2) + '\n', encoding='utf8')


if __name__ == '__main__':
    main()
