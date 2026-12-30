"""P30: kill only lab workers on fresh NTFS fixtures, then verify frozen CLI recovery."""
import argparse
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading
import zipfile

from p02_benchmark import MIB, commands, file_record, storage, verify_output
from p03_profile import environment, generated_zip, invoke, verified_status
from p20_recovery import check
from p22_recovery import checkpoint, cross_version
from p24_recovery import FRAME, POINTS, RESUME, between_files, interrupt, replay

MEMBER = ['StageSynced', *FRAME, 'Staged', 'Renamed', 'DirectoriesSynced', *FRAME, 'Published']
SAFE = ['JournalCreated', 'StageWriting', *MEMBER, *MEMBER, *FRAME, 'Done']


def snapshot(folder):
    return {p.relative_to(folder).as_posix(): file_record(p) if p.is_file() else None
            for p in folder.rglob('*')}


def refusal(cli, folder, args, message=None):
    before = snapshot(folder)
    _, out, error = invoke(cli, args, folder, expected_exit=1)
    assert snapshot(folder) == before and error.strip()
    if message:
        assert message in out + error, (out, error)


def stop(command, folder, target, sequence=None):
    with subprocess.Popen(command, cwd=folder, env=environment(False), stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE) as child:
        timer = threading.Timer(60, child.kill)
        timer.start()
        try:
            for i, raw in enumerate(child.stdout):
                line = raw.decode('utf8').strip()
                if sequence:
                    assert line == sequence[i], (i, line, sequence[i])
                elif not line.startswith('CHECKPOINT '):
                    continue
                if (i if sequence else line) == target:
                    child.kill()
                    assert child.wait(timeout=10) != 0
                    return
                child.stdin.write(b'continue\n')
                child.stdin.flush()
            raise ValueError(f'Worker exited before {target}')
        finally:
            timer.cancel()
            if child.poll() is None:
                child.kill()


def safe(cli, folder, helper, mode, index):
    source, expected = generated_zip(folder, [('a/x.bin', 256 * 1024), ('b/y.bin', 4096)],
                                     zipfile.ZIP_DEFLATED)
    original = file_record(source)
    stop([helper, mode], folder, index, SAFE)
    assert file_record(source) == original
    invoke(cli, RESUME, folder)
    verify_output(folder / 'out', expected)
    assert checkpoint(cli, folder)['done'] and file_record(source) == original
    return dict(mode=mode, index=index, point=SAFE[index], verified=len(expected),
                original=original, preserved=True)


def selection(cli, folder, mode):
    entries = [('keep/أ.bin', 4096), ('keep/sub/b', 123), ('keep-old/other', 4096)]
    source, expected = generated_zip(folder, entries, zipfile.ZIP_DEFLATED)
    original = file_record(source)
    args = commands('arcsafe', mode, 'select', source.name, None)[1]
    if mode == 'max-space':
        refusal(cli, folder, args + ['--select', 'keep'], '--select requires Safe')
        return dict(mode=mode, selection='rejected', preserved=True)
    refusal(cli, folder, args + ['--select', 'missing'])
    _, text, _ = invoke(cli, args + ['--select', 'keep'], folder)
    if mode == 'smart':
        assert 'The selected extraction options require Safe' in text
    verify_output(folder / 'out', {k: v for k, v in expected.items() if k.startswith('keep/')})
    assert checkpoint(cli, folder)['done'] and file_record(source) == original
    return dict(mode=mode, selection='keep', missing_refused=True, verified=2, preserved=True)


def smart_release(cli, folder):
    # Restrict only the job's allowance. Actual free space remains above 4 GiB.
    entries = [(f'item{i}', 12 * MIB) for i in range(8)]
    source, expected = generated_zip(folder, entries, zipfile.ZIP_STORED)
    with zipfile.ZipFile(source) as bundle:
        end = bundle.infolist()[-1].header_offset
    original = source.read_bytes()
    reserve = shutil.disk_usage(folder).free - 56 * MIB
    plan, args = commands('arcsafe', 'smart', 'many', source.name, reserve)
    _, text, _ = invoke(cli, plan, folder)
    assert 'the qualified Max-Space plan fits' in text, text
    refusal(cli, folder, args, '--yes')
    assert snapshot(folder) == {source.name: file_record(source)} and source.read_bytes() == original
    stop([cli, *args, '--yes', '--checkpoint-stdio'], folder, 'CHECKPOINT 1 CutRecorded')
    assert source.read_bytes() == original[:end]
    assert file_record(folder / 'out/item7') == expected['item7']
    refusal(cli, folder, RESUME, '--yes')
    invoke(cli, [*RESUME, '--yes'], folder)
    verify_output(folder / 'out', expected)
    assert verified_status(cli, folder)['completed'] == len(expected) and not source.stat().st_size
    return dict(mode='smart', concrete='max-space', consent_checks=2, prefix=end,
                point='CutRecorded', verified=len(expected), reserve=reserve)


def journal(cli, folder, damage):
    source, expected = generated_zip(folder, [('a', 4096), ('b', 256 * 1024)], zipfile.ZIP_STORED)
    args = commands('arcsafe', 'max-space', 'small-files', source.name, None)[1]
    interrupt(cli, folder, args, POINTS.index('CutRecorded'))
    log = folder / RESUME[1]
    data = log.read_bytes()
    if damage == 'corrupt':
        log.write_bytes(data[:-1] + bytes([data[-1] ^ 1]))
    elif damage == 'header':
        log.write_bytes(data[:10])
    else:
        log.write_bytes(data[:-3])
    refusal(cli, folder, RESUME)
    if damage != 'tail':
        refusal(cli, folder, [*RESUME, '--yes'])
        log.write_bytes(data)
    invoke(cli, [*RESUME, '--yes'], folder)
    verify_output(folder / 'out', expected)
    assert verified_status(cli, folder)['done'] and not source.stat().st_size
    return dict(journal=damage, restored_by_lab=damage != 'tail', verified=len(expected))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('report', type=Path)
    parser.add_argument('groups', nargs='+', choices=['matrix', 'negative', 'smart', 'reserve'])
    parser.add_argument('--binary-dir', type=Path, default=Path('target/p30'))
    parser.add_argument('--helper', type=Path, default=Path('target/release/examples/p30_safe.exe'))
    args = parser.parse_args()
    root = args.binary_dir.resolve(strict=True)
    cli = root / 'arcsafe.exe'
    helper = args.helper.resolve(strict=True)
    old = Path('lab/performance/baselines/p20/arcsafe.exe').resolve(strict=True)
    if not __debug__ or storage(root) != dict(filesystem='NTFS', fixed=True):
        parser.error('Requires fixed NTFS with assertions enabled')
    with args.report.open('x', encoding='utf8') as out:
        def emit(**record):
            print(json.dumps(record), file=out, flush=True)

        def run(test, *params):
            if shutil.disk_usage(root).free < 5 * 1024 * MIB:
                raise ValueError('Requires 5 GiB free')
            with tempfile.TemporaryDirectory(dir=root) as scratch:
                row = test(cli, Path(scratch), *params)
                emit(test=test.__name__, **row)

        def cut(index, change=None):
            with tempfile.TemporaryDirectory(dir=root) as scratch:
                emit(test='max-space', **replay(cli, cli, Path(scratch), index, change))

        emit(cli=file_record(cli), helper=file_record(helper), old=file_record(old))
        for group in args.groups:
            if group == 'matrix':
                for mode in ('safe', 'smart'):
                    for i in range(len(SAFE)):
                        run(safe, helper, mode, i)
                for i in range(len(POINTS)):
                    cut(i)
            elif group == 'negative':
                for change in ('source', 'output'):
                    cut(POINTS.index('CutRecorded'), change)
                cut(POINTS.index('BeforeTruncate'), 'output')
                for damage in ('corrupt', 'header', 'tail'):
                    run(journal, damage)
                for mode in ('safe', 'smart', 'max-space'):
                    run(selection, mode)
                with tempfile.TemporaryDirectory(dir=root) as scratch:
                    emit(test='legacy-safe', **cross_version(old, cli, Path(scratch)))
            elif group == 'smart':
                run(smart_release)
            elif group == 'reserve':
                run(between_files)
                with tempfile.TemporaryDirectory(dir=root) as scratch:
                    emit(test='reserve', **check(cli, cli, Path(scratch), 'pressure'))
            print(group, 'PASS', flush=True)


if __name__ == '__main__':
    main()
