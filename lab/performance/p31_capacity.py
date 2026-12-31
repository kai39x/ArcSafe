"""Narrow success/failure intervals on a disposable P31 VHDX, at 256 MiB reserve."""
import argparse
import ctypes
import json
import os
from pathlib import Path
import re
import shutil
import tempfile

from p31_compare import GROUPS, MODES, ROOT, builds, engine, fixture, p, require

CLUSTER = 4096
RESERVE = p.KEEP_FREE
CASES = (*GROUPS['zip'], *GROUPS['packed'], *GROUPS['small'])


def validate(volume, token):
    label = ctypes.create_unicode_buffer(64)
    kernel = ctypes.WinDLL('kernel32', use_last_error=True)
    require(kernel.GetVolumeInformationW(str(volume), label, len(label), None, None, None, None, 0)
            and label.value == 'ArcSafe31-' + token[:12], 'VHDX label mismatch')
    require(volume.drive.upper() != os.environ['SystemDrive'].upper()
            and p.storage(volume) == dict(filesystem='NTFS', fixed=True)
            and 450*p.MIB < shutil.disk_usage(volume).total <= 512*p.MIB, 'Unexpected storage')


def adjust(volume, token, pad, budget):
    validate(volume, token)
    require(RESERVE <= budget <= RESERVE + 96*p.MIB, 'Unsafe budget')
    for _ in range(15):
        delta = shutil.disk_usage(volume).free - budget
        if not delta:
            return
        with pad.open('r+b', buffering=0) as stream:
            stream.seek(0, os.SEEK_END)
            target = stream.tell() + delta
            require(0 <= target <= 256*p.MIB, 'Unexpected padding')
            if delta < 0:
                stream.truncate(target)
            else:
                while stream.tell() < target:
                    require(shutil.disk_usage(volume).free > 250*p.MIB, 'Unexpected volume usage')
                    block = b'P' * min(p.MIB, target - stream.tell())
                    require(stream.write(block) == len(block), 'Short padding write')
            os.fsync(stream.fileno())
    raise ValueError('Starting capacity did not stabilize')


def trial(volume, token, pad, key, binary, case, mode, parts, source, expected, budget):
    validate(volume, token)
    with tempfile.TemporaryDirectory(dir=volume) as path:
        folder = Path(path)
        for part in parts:
            shutil.copyfile(part, folder / part.name)
        state = folder / 'state'
        state.mkdir()
        env = dict(os.environ, LOCALAPPDATA=str(state), APPDATA=str(state))
        env.pop('ARCSAFE_TIMINGS', None)
        env.pop('HATCHZIP_PASSWORD', None)
        original = {name: p.file_record(folder / name) for name in source}
        require(original == source, 'Disposable input mismatch')
        alloc = p.work_allocation(folder)
        require(alloc is not None, 'Missing initial allocation')
        cmd = p.commands(engine(key), mode, case, parts[0].name, RESERVE)[1]
        adjust(volume, token, pad, budget)
        result = p.measure([binary, *cmd], folder, alloc, env)
        require(result['samples'][0][1] == budget, 'Starting free space drift')
        after = shutil.disk_usage(volume).free
        rc = result['returncode']
        log = result['log'].replace(str(folder), '<trial>')
        existing = [folder / name for name in source if (folder / name).exists()]
        unchanged = {part.name: p.file_record(part) for part in existing} == original
        if mode == 'safe':
            require(unchanged, 'Preserving extraction changed input')
        if not rc:
            p.verify_output(folder / 'out', expected)
            if mode == 'max-space':
                require(sum(map(p.shared_allocation, existing)) < alloc, 'No release')
            status = 'ok' if after >= RESERVE else 'completed-below-reserve'
        elif rc == 3 and re.search('space|available|free|disk|need|short|fit', log, re.I):
            untouched = (unchanged and not (folder / 'out').exists()
                         and not (folder / 'job.journal').exists())
            status = 'refused' if untouched else 'stopped'
        else:
            status = 'error'
        return dict(case=case, mode=mode, build=key, start=budget, after=after, exit=rc,
                    status=status, unchanged=unchanged, verified=0 if rc else len(expected),
                    job=result['peakAdditionalJobBytes'], volume=result['peakVolumeUsedDeltaBytes'],
                    log=log)


def search(at, guess, tolerance):
    # Test coarse failures, then bracket the predicted transition with real extracts.
    low = RESERVE
    high = RESERVE + 96*p.MIB
    require(not at(low), 'No failing lower bound')
    pivot = min(high, max(low+CLUSTER, (guess + CLUSTER-1)//CLUSTER*CLUSTER))
    if pivot - tolerance > low:
        if at(pivot - tolerance):
            high = pivot - tolerance
        else:
            low = pivot - tolerance
    if high > pivot:
        if at(pivot):
            high = pivot
        else:
            low = pivot
            step = tolerance
            while True:
                probe = min(high, low + step)
                if at(probe):
                    high = probe
                    break
                require(probe < high, 'No successful upper bound')
                low = probe
                step *= 2
    while high - low > tolerance:
        mid = (high + low)//(2*CLUSTER)*CLUSTER
        if at(mid):
            high = mid
        else:
            low = mid
    again = [at(low), at(high)]
    return dict(low=low, high=high, repeated=again == [False, True])


def estimate(case, mode, key):
    group = next(g for g in GROUPS if case in GROUPS[g])
    with (ROOT / f'{group}.jsonl').open(encoding='utf8') as stream:
        row = next(r for r in map(json.loads, stream) if r.get('build') == key and
                   r['mode'] == mode and r['reserve'] == RESERVE and r['case'] == case)
    log = row['preflightLog']
    if key != 'hatchzip':
        return int(re.search(r'Estimated peak additional bytes: (\d+)', log)[1])
    match = re.search(r'required\s+([\d.]+) ([kKMG]?B)', log)
    scale = {'B': 1, 'kB': 1000, 'KB': 1000, 'MB': 10**6, 'GB': 10**9}
    require(match, 'Unknown space estimate')
    return RESERVE + int(float(match[1])*scale[match[2]])


def run(token, cases, suffix):
    bins = builds()
    require(re.fullmatch('[0-9a-f]{32}', token) and suffix.isalnum(), 'Invalid run name')
    run_dir = ROOT / token
    letter = (run_dir / 'ready.txt').read_text(encoding='ascii').strip()
    require(re.fullmatch('[D-Z]', letter) and (run_dir / 'p31.vhdx').is_file()
            and not (run_dir / 'detached.txt').exists(), 'Invalid lab drive')
    volume = Path(letter + ':/')
    validate(volume, token)
    with (ROOT / f'capacity{suffix}.jsonl').open('x', encoding='utf8') as out, \
            tempfile.TemporaryDirectory(dir=volume) as temp:
        pad = Path(temp) / 'pad'
        pad.touch(exist_ok=False)
        def emit(**row):
            print(json.dumps(row), file=out, flush=True)
        emit(total=shutil.disk_usage(volume).total, reserve=RESERVE,
             hashes={key: p.hash_file(path) for key, path in bins.items()})
        for case in cases:
            with tempfile.TemporaryDirectory(dir=ROOT) as scratch:
                parts, expected, _ = fixture(case, Path(scratch))
                source = {part.name: p.file_record(part) for part in parts}
                emit(case=case, source=source, expected=expected)
                for mode in MODES:
                    for key, binary in bins.items():
                        def at(budget):
                            r = trial(volume, token, pad, key, binary, case, mode,
                                      parts, source, expected, budget)
                            emit(**r)
                            require(r['status'] != 'error', r)
                            return r['status'] == 'ok'
                        result = search(at, estimate(case, mode, key),
                                        16*CLUSTER if key == 'hatchzip' else CLUSTER)
                        emit(case=case, mode=mode, build=key, **result)
                        print(case, mode, key, result, flush=True)
    require(bins == builds(), 'Build changed')


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('token')
    parser.add_argument('suffix')
    parser.add_argument('--case', choices=CASES, action='append')
    args = parser.parse_args()
    run(args.token, args.case or CASES, args.suffix)
