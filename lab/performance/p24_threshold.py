"""Compare exact starting free bytes on the new, dedicated P24 test VHDX only."""
import ctypes
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

from p02_benchmark import KEEP_FREE, MIB, commands, file_record, storage, verify_output, zip_fixture
from p03_profile import environment, verified_status


def require(condition, context):
    if not condition:
        raise ValueError(context)


def validate(volume, token):
    label = ctypes.create_unicode_buffer(64)
    kernel = ctypes.WinDLL('kernel32', use_last_error=True)
    require(kernel.GetVolumeInformationW(str(volume), label, len(label), None, None, None, None, 0)
            and label.value == 'ArcSafe24-' + token[:12], 'VHDX label mismatch')
    require(volume.drive.upper() != os.environ['SystemDrive'].upper()
            and storage(volume) == dict(filesystem='NTFS', fixed=True)
            and 300*MIB < shutil.disk_usage(volume).total <= 384*MIB, 'Unexpected storage')


def set_free(path, target):
    # Only a new private file on the disposable volume. Never write to exhaustion.
    require(target >= 18*MIB, 'Headroom floor')
    block = b'x' * MIB
    for attempt in range(12):
        delta = shutil.disk_usage(path.parent).free - target
        if not delta:
            return
        with path.open('r+b' if attempt else 'xb', buffering=0) as filler:
            filler.seek(0, os.SEEK_END)
            size = filler.tell() + delta
            require(0 <= size <= 366*MIB, 'Unexpected allocation')
            if delta < 0:
                filler.truncate(size)
                filler.seek(size)
            else:
                while filler.tell() < size:
                    require(shutil.disk_usage(path.parent).free > 16*MIB, 'Unexpected space loss')
                    count = min(MIB, size - filler.tell())
                    require(filler.write(block[:count]) == count, 'Short write')
            os.fsync(filler.fileno())
    raise ValueError('Could not stabilize starting free bytes')


def trial(binary, volume, token, reserve, delta):
    validate(volume, token)
    with tempfile.TemporaryDirectory(dir=volume) as scratch:
        folder = Path(scratch)
        (source,), expected, _ = zip_fixture('small-files', folder)
        original = file_record(source)
        cmd = commands('arcsafe', 'max-space', 'small-files', source.name, reserve)[1]
        budget = 19648512 + (reserve or 0) + delta
        set_free(folder / 'padding', budget)
        start = shutil.disk_usage(folder).free
        require(start == budget, ('Capacity drift', start, budget))
        proc = subprocess.run([binary, *cmd], cwd=folder, env=environment(False),
                              capture_output=True, timeout=90)
        after = shutil.disk_usage(folder).free
        if proc.returncode == 3:
            require(b'Insufficient free space' in proc.stderr + proc.stdout
                    and not (folder / 'out').exists() and not (folder / 'job.journal').exists()
                    and file_record(source) == original, 'Refusal changed the job')
        else:
            require(proc.returncode == 0, (proc.returncode, proc.stderr[-300:]))
            verify_output(folder / 'out', expected)
            verified_status(binary, folder)
            require(source.stat().st_size == 0 and after >= (reserve or 0), 'Release or reserve')
        return dict(build=binary.name, reserve=reserve, start=start, after=after,
                    exit=proc.returncode, verified=0 if proc.returncode else len(expected),
                    archive=original)


def main(token):
    require(re.fullmatch('[0-9a-f]{32}', token), 'Invalid run ID')
    root = Path('target/p24').resolve(strict=True)
    run = root / token
    letter = (run / 'ready.txt').read_text(encoding='ascii').strip()
    require(re.fullmatch('[D-Z]', letter) and (run / 'p24.vhdx').is_file(), 'Invalid lab drive')
    volume = Path(letter + ':/')
    validate(volume, token)
    require(shutil.disk_usage(volume).free > 290*MIB, 'Expected fresh VHDX')
    builds = [root.parent / 'p22/p22.exe', root / 'p24.exe']
    with (root / 'threshold.jsonl').open('x', encoding='utf-8') as out:
        print(json.dumps(dict(builds=[file_record(b) for b in builds],
                              total=shutil.disk_usage(volume).total)), file=out, flush=True)
        for reserve in (None, KEEP_FREE):
            for delta in (-4096, 0):
                for binary in builds if delta else reversed(builds):
                    row = trial(binary, volume, token, reserve, delta)
                    print(json.dumps(row), file=out, flush=True)
                    print(binary.name, row['start'], row['exit'], flush=True)
                    require(row['exit'] == (3 if delta else 0), 'Unexpected capacity threshold')


if __name__ == '__main__':
    main(sys.argv[1])
