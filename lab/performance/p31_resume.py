"""Repeat the variable Stored and RAR streaming boundary and resume any stopped test jobs."""
import json
from pathlib import Path
import shutil
import sys
import tempfile

from p31_capacity import RESERVE, ROOT, adjust, builds, estimate, fixture, p, require, validate
from p03_profile import environment, verified_status


def attempt(case, volume, token, pad, key, binary, start):
    validate(volume, token)
    with tempfile.TemporaryDirectory(dir=volume) as temp:
        folder = Path(temp)
        parts, expected, _ = fixture(case, folder)
        before = {part.name: p.file_record(part) for part in parts}
        initial = sum(map(p.shared_allocation, parts))
        cmd = p.commands('arcsafe', 'max-space', case, parts[0].name, RESERVE)[1]
        adjust(volume, token, pad, start)
        require(shutil.disk_usage(volume).free == start, 'Drift')
        proc = p.capture([binary, *cmd], folder, environment(False))
        rc = proc['returncode']
        changed = {part.name: p.file_record(part) for part in parts if part.exists()} != before
        remaining = sum(p.shared_allocation(part) for part in parts if part.exists())
        after = shutil.disk_usage(volume).free
        if rc:
            require(rc == 3 and 'Insufficient' in proc['log'] and
                    (folder / 'job.journal').is_file(), proc)
            adjust(volume, token, pad, RESERVE + 96*p.MIB)
            resumed = p.capture([binary, 'resume', 'job.journal', '--yes'], folder, environment(False))
            require(not resumed['returncode'], resumed)
        state = verified_status(binary, folder)
        p.verify_output(folder / 'out', expected)
        require(shutil.disk_usage(volume).free >= RESERVE and
                sum(p.shared_allocation(part) for part in parts if part.exists()) < initial, 'Unexpected completion')
        return dict(case=case, build=key, start=start, exit=rc, changed=changed, remainingAllocation=remaining,
                    freeAfterExtract=after, resumed=bool(rc), done=state['done'],
                    original=before, verified=expected)


def main(token, suffix):
    import re
    require(re.fullmatch('[a-f0-9]{32}', token) and suffix.isalnum(), 'Bad run')
    folder = ROOT / token
    letter = (folder / 'ready.txt').read_text(encoding='ascii').strip()
    require(re.fullmatch('[D-Z]', letter) and (folder / 'p31.vhdx').is_file()
            and not (folder / 'detached.txt').exists(), 'Bad disk')
    volume = Path(letter + ':/')
    validate(volume, token)
    bins = builds()
    keys = ('p30', 'pre20')
    with tempfile.TemporaryDirectory(dir=volume) as path, \
            (ROOT / f'recovery{suffix}.jsonl').open('x', encoding='utf8') as out:
        pad = Path(path) / 'pad'
        pad.touch(exist_ok=False)
        for case in ('stored', 'split-rar'):
            base = (estimate(case, 'max-space', 'p30')+4095)//4096*4096
            require(base == (estimate(case, 'max-space', 'pre20')+4095)//4096*4096,
                    'Plan changed')
            for i in range(4):
                for delta in (0, 512*1024):
                    for key in keys if i % 2 == 0 else keys[::-1]:
                        row = attempt(case, volume, token, pad, key, bins[key], base + delta)
                        print(json.dumps(row), file=out, flush=True)
                        print(case, i, delta, key, row['exit'], row['done'], flush=True)
    require(builds() == bins, 'Build changed')


if __name__ == '__main__':
    main(*sys.argv[1:])
