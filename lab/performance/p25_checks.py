"""P25 process interruption checks and equal-reserve comparisons on disposable copies."""
import json
from pathlib import Path
import shutil
import tempfile
import zipfile

from p02_benchmark import MIB, file_record, measure, shared_allocation, storage, verify_output, work_allocation
from p03_profile import environment, extract_options, generated_zip, invoke, stop_at, verified_status
from p07_streaming import exhaust_headroom
from p25_stored import BUILDS, WORK
from streaming import exercise, fixture


def guard(binary, root, archive, expected, point):
    with tempfile.TemporaryDirectory(dir=root) as temp:
        folder = Path(temp)
        source = folder / archive.name
        shutil.copyfile(archive, source)
        original = file_record(archive)
        opts = extract_options(archive, 'max-space', 1, ['--stream=16'])
        if point == 'pressure':
            reserve = shutil.disk_usage(folder).free - 80 * MIB
            opts[opts.index('--keep-free') + 1] = str(reserve)
            result = exhaust_headroom(binary, opts, folder, reserve)
        else:
            result = stop_at(binary, ['extract', *opts, '--yes'], folder, point, False, False)
        journal = folder / 'job.journal'
        snapshot = file_record(journal)
        if not result['exit'] or file_record(source) != original or (folder / 'out/payload.bin').exists():
            raise ValueError('Unexpected publication or release')
        invoke(binary, ['resume', journal.name], folder, expected_exit=1)
        if file_record(source) != original or file_record(journal) != snapshot:
            raise ValueError('Consent refusal changed source or journal')
        invoke(binary, ['resume', journal.name, '--yes'], folder)
        verify_output(folder / 'out', expected)
        return dict(point=point, stopped=result, state=verified_status(binary, folder), expected=expected)


def budget(binary, folder, archive, expected, reserve, tight):
    src = folder / archive.name
    shutil.copyfile(archive, src)
    if file_record(src) != file_record(archive):
        raise ValueError('Source copy mismatch')
    if tight:
        with (folder / 'padding').open('xb', buffering=0) as padding:
            block = b'x' * MIB
            for _ in range(192):
                if padding.write(block) != MIB:
                    raise ValueError('Short write')
    opts = extract_options(archive, 'max-space', 1, ['--stream=16'])
    opts[opts.index('--keep-free') + 1] = str(reserve)
    before = shared_allocation(src)
    headroom = shutil.disk_usage(folder).free - reserve
    if not (40*MIB < headroom < 96*MIB if tight else headroom > 192*MIB):
        raise ValueError(f'Background activity changed headroom: {headroom}')
    row = measure([binary, 'extract', *opts, '--yes'], folder, work_allocation(folder), environment(False))
    log = row.pop('log')
    samples = row.pop('samples')
    minimum = min(free for _, free, _ in samples) - reserve
    if row['returncode'] or minimum < 0:
        raise ValueError(log.replace(str(folder), '<trial>'))
    verify_output(folder / 'out', expected)
    state = verified_status(binary, folder)
    released = before - shared_allocation(src)
    if released <= 0 or released != state['recordedAllocatedRelease']:
        raise ValueError('Release differs')
    return dict(headroom=headroom, minimum=minimum, released=released, verified=1, **row)


def compatibility(writer, reader, folder):
    archive, expected = generated_zip(folder, [('payload.bin', 96*MIB)], zipfile.ZIP_STORED)
    opts = extract_options(archive, 'max-space', 1, ['--adaptive'])
    stopped = stop_at(BUILDS[writer], ['extract', *opts, '--yes'], folder,
                      'StreamChunkRecorded', False, True)
    journal = 'job.journal'
    _, report, _ = invoke(BUILDS[reader], ['status', journal, '--verify-json'], folder)
    state = json.loads(report)
    if not stopped['exit'] or state['done'] or state['streamChunks'] < 2:
        raise ValueError('Expected a committed group of checkpoints')
    invoke(BUILDS[reader], ['resume', journal, '--yes'], folder)
    verify_output(folder / 'out', expected)
    return dict(writer=writer, reader=reader, before=state, after=verified_status(BUILDS[reader], folder))


def floor_check(binary, size, folder):
    archive, expected = generated_zip(folder, [('payload.bin', size*MIB)], zipfile.ZIP_STORED)
    original = file_record(archive)
    opts = extract_options(archive, 'max-space', 1, [])
    _, plan, _ = invoke(binary, ['plan', *opts], folder)
    floor = next(int(line.split(': ')[1]) for line in plan.splitlines()
                 if line.startswith('Estimated peak additional bytes: ')) - 256*MIB
    if not 8*MIB < floor < size*MIB:
        raise ValueError(f'Unexpected streaming estimate {floor}')
    for delta in (-4*MIB, 4*MIB):
        reserve = shutil.disk_usage(folder).free - floor - delta
        opts[opts.index('--keep-free') + 1] = str(reserve)
        _, stdout, stderr = invoke(binary, ['extract', *opts, '--yes'], folder,
                                   expected_exit=3 if delta < 0 else 0)
        if delta < 0:
            if ('Insufficient free space' not in stdout + stderr or file_record(archive) != original
                    or (folder / 'out').exists() or (folder / 'job.journal').exists()):
                raise ValueError('Unexpected refusal')
        else:
            if shutil.disk_usage(folder).free < reserve:
                raise ValueError('Reserve breached')
            verify_output(folder / 'out', expected)
            state = verified_status(binary, folder)
    return dict(size=size, floor=floor, refused=floor-4*MIB, accepted=floor+4*MIB,
                released=state['recordedAllocatedRelease'], verified=1)


def main():
    if not __debug__ or storage(WORK) != dict(filesystem='NTFS', fixed=True):
        raise RuntimeError('Need NTFS and enabled assertions')
    if shutil.disk_usage(WORK).free < 8192*MIB:
        raise RuntimeError('Need 8 GiB free')
    keys = ['p24', 'trial']
    with (WORK / 'checks.jsonl').open('x', encoding='utf-8') as out:
        def save(**data):
            print(json.dumps(data), file=out, flush=True)

        save(builds={k: file_record(BUILDS[k]) for k in keys})
        with tempfile.TemporaryDirectory(dir=WORK) as parent:
            root = Path(parent)
            archive, expected = generated_zip(root, [('payload.bin', 96*MIB)], zipfile.ZIP_STORED)
            save(archive=file_record(archive), expected=expected)
            for pair in range(5):
                reserve = shutil.disk_usage(root).free - (96 + 264)*MIB
                for tight in (True, False) if pair % 2 == 0 else (False, True):
                    for key in keys if pair % 2 == 0 else reversed(keys):
                        with tempfile.TemporaryDirectory(dir=root) as temp:
                            row = budget(BUILDS[key], Path(temp), archive, expected, reserve, tight)
                            save(build=key, pair=pair, tight=tight, reserve=reserve, **row)
            for key in keys:
                for point in ('pressure', 'StreamChunkReady'):
                    save(build=key, **guard(BUILDS[key], root, archive, expected, point))
        with tempfile.TemporaryDirectory(dir=WORK) as parent:
            archive, payload = fixture(Path(parent), 'stored', 96)
            for point, occurrence in [('StreamChunkReady', 1), ('StreamSparseMarked', 1),
                                      ('StreamHoleZeroed', 1), ('StreamHoleSynced', 1),
                                      ('StreamChunkRecorded', 1), ('StreamBatchWriting', 2)]:
                with tempfile.TemporaryDirectory(dir=parent) as temp:
                    save(build='trial', **exercise(BUILDS['trial'], Path(temp), archive, payload,
                                                   '16', point, occurrence,
                                                   point in ('StreamChunkReady', 'StreamHoleSynced')))
        for writer, reader in (('p24', 'trial'), ('trial', 'p24')):
            with tempfile.TemporaryDirectory(dir=WORK) as temp:
                save(**compatibility(writer, reader, Path(temp)))
        for size in (96, 1024):
            for key in keys:
                with tempfile.TemporaryDirectory(dir=WORK) as temp:
                    save(build=key, **floor_check(BUILDS[key], size, Path(temp)))


if __name__ == '__main__':
    main()
