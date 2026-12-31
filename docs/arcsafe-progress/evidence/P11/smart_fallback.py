"""Verify consent and extraction when only Smart's Max-Space plan fits."""

import argparse
import json
from pathlib import Path
import re
import shutil
import sys
import tempfile
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parents[4] / 'lab' / 'performance'))
from p02_benchmark import MIB, file_record, shared_allocation, storage, verify_output
from p09_release_choice import STREAM, generated_zip, invoke, options, strategy, verified_status


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('work', type=Path)
    args = parser.parse_args()
    cli = args.cli.resolve(strict=True)
    work = args.work.resolve(strict=True)
    if storage(work) != {'filesystem': 'NTFS', 'fixed': True} or shutil.disk_usage(work).free < 2 * 1024 * MIB:
        raise ValueError('Need fixed local NTFS with at least 2 GiB free')
    with tempfile.TemporaryDirectory(dir=work, prefix='smart-fallback-') as scratch:
        job = Path(scratch)
        archive, expected = generated_zip(job, [('payload.bin', 64 * MIB)], zipfile.ZIP_STORED)
        original = file_record(archive)
        allocation = shared_allocation(archive)
        _, probe, _ = invoke(cli, ['plan', *options(extra=['--prefer-speed'])], job)
        eof = int(re.search(r'^Truncation estimate: (\d+) bytes', probe, re.MULTILINE)[1])
        stream = int(re.search(r'^Sparse streaming estimate: (\d+) bytes', probe, re.MULTILINE)[1])
        free = shutil.disk_usage(job).free
        if stream >= eof:
            raise ValueError('Expected distinct eligible space estimates')
        reserve = free - (eof + stream) // 2
        smart = options(mode='smart', reserve=reserve, extra=['--prefer-speed'])
        _, plan, _ = invoke(cli, ['plan', *smart], job)
        if 'Smart recommendation: max-space' not in plan or strategy(plan) != STREAM:
            raise ValueError('Smart did not select the qualified streaming plan')
        command = ['extract', *smart]
        _, _, refusal = invoke(cli, command, job, expected_exit=1)
        if ('--yes' not in refusal or file_record(archive) != original
                or (job / 'out').exists() or (job / 'job.journal').exists()):
            raise ValueError('Declining consent did not preserve the workspace')
        _, stdout, stderr = invoke(cli, [*command, '--yes'], job)
        verify_output(job / 'out', expected)
        after = shared_allocation(archive)
        checkpoint = verified_status(cli, job)
        if (after >= allocation or strategy(stdout + stderr) != STREAM
                or checkpoint['recordedAllocatedRelease'] != allocation - after):
            raise ValueError('Smart did not execute the selected Max-Space plan')
        print(json.dumps(dict(
            binary=file_record(cli), source_before=original, expected=expected,
            planned_headroom_bytes=free - reserve, source_allocated_before=allocation,
            source_allocated_after=after, command=command, consent_refused=True,
            confirmed_command=[*command, '--yes'], checkpoint=checkpoint,
        ), indent=2))


if __name__ == '__main__':
    main()
