"""Compare preserving and in-place extraction on disposable Windows NTFS fixtures."""

import argparse
from contextlib import nullcontext
import ctypes
from ctypes import wintypes
import hashlib
import json
import os
from pathlib import Path
import platform
import random
import shutil
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from unittest.mock import patch
import zipfile
import zlib

if sys.platform == 'win32':
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'ntfs'))
    from stage41_extreme import hash_file, make_zip, process_counters, shared_allocation, work_allocation


MIB = 1024**2
SEED = 2202
KEEP_FREE = 256 * MIB
SAMPLE_SECONDS = 0.05
QUICK = ('stored', 'deflate', 'small-files')
EXPANDED = ('zip64', 'solid-7z', 'split-rar')
LARGE_CASE = 'zip64-10g'
LARGE_BYTES = 10 * 1024**3
METRICS = ('preflightSeconds', 'extractSeconds', 'totalCliSeconds', 'verifySeconds', 'endToEndSeconds',
           'peakAdditionalJobBytes', 'peakVolumeUsedDeltaBytes', 'peakWorkingSetBytes')


def storage(path):
    kernel = ctypes.WinDLL('kernel32', use_last_error=True)
    volume = ctypes.create_unicode_buffer(32768)
    fs = ctypes.create_unicode_buffer(64)
    kernel.GetVolumePathNameW.argtypes = (wintypes.LPCWSTR, wintypes.LPWSTR, wintypes.DWORD)
    kernel.GetDriveTypeW.argtypes = (wintypes.LPCWSTR,)
    kernel.GetVolumeInformationW.argtypes = (
        wintypes.LPCWSTR, wintypes.LPWSTR, wintypes.DWORD, ctypes.c_void_p,
        ctypes.c_void_p, ctypes.c_void_p, wintypes.LPWSTR, wintypes.DWORD)
    if not kernel.GetVolumePathNameW(str(path), volume, len(volume)):
        raise ctypes.WinError(ctypes.get_last_error())
    if not kernel.GetVolumeInformationW(volume, None, 0, None, None, None, fs, len(fs)):
        raise ctypes.WinError(ctypes.get_last_error())
    return dict(filesystem=fs.value, fixed=kernel.GetDriveTypeW(volume) == 3)


def file_record(path):
    return dict(bytes=path.stat().st_size, sha256=hash_file(path))


def write_payload(stream, size, rng, compressible=False):
    digest = hashlib.sha256()
    for offset in range(0, size, MIB):
        count = min(size - offset, MIB)
        random_bytes = count // 2 if compressible else count
        block = rng.randbytes(random_bytes) + b'A' * (count - random_bytes)
        stream.write(block)
        digest.update(block)
    return dict(bytes=size, sha256=digest.hexdigest())


def zip_fixture(case, folder):
    if case == LARGE_CASE:
        archive = folder / 'sample.zip'
        digests = make_zip(archive, LARGE_BYTES, 0, zipfile.ZIP_DEFLATED)
        expected = {name: dict(bytes=LARGE_BYTES, sha256=digest) for name, digest in digests.items()}
        return [archive], expected, []
    if case == 'stored':
        entries = [('payload.bin', 64 * MIB, False)]
    elif case == 'deflate':
        entries = [(f'group-{i // 4}/data-{i:02}.bin', 4 * MIB, True) for i in range(12)]
    elif case == 'small-files':
        entries = [(f'group-{i // 64}/data-{i:03}.bin', 4096, False) for i in range(512)]
    else:
        entries = [('stored.bin', 64 * MIB, False), ('deflated.bin', 16 * MIB, True)]
    rng = random.Random(SEED)
    expected = {}
    archive = folder / 'sample.zip'
    # Force a ZIP64 directory on a compact fixture, as in the stage 14 lab.
    limits = patch.object(zipfile, 'ZIP64_LIMIT', MIB) if case == 'zip64' else nullcontext()
    with limits, zipfile.ZipFile(archive, 'x') as bundle:
        for name, size, deflate in entries:
            info = zipfile.ZipInfo(name)
            info.file_size = size
            info.compress_type = zipfile.ZIP_DEFLATED if deflate else zipfile.ZIP_STORED
            with bundle.open(info, 'w') as stream:
                expected[name] = write_payload(stream, size, rng, deflate)
    if case == 'zip64':
        with archive.open('r+b') as stream:
            stream.seek(-42, os.SEEK_END)
            if stream.read(4) != b'PK\x06\x07':
                raise ValueError('Fixture lacks a ZIP64 end-of-directory locator')
            stream.seek(-22, os.SEEK_END)
            if stream.read(4) != b'PK\x05\x06':
                raise ValueError('Fixture lacks the classic end-of-directory record')
            # Refer readers to ZIP64 for the entry counts, directory size and offset.
            stream.seek(4, os.SEEK_CUR)
            stream.write(b'\xff' * 12)
    return [archive], expected, []


def capture(command, cwd=None, env=None):
    started = time.perf_counter()
    child = subprocess.run(command, cwd=cwd, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                           stderr=subprocess.STDOUT, text=True, encoding='utf-8', errors='replace')
    return dict(returncode=child.returncode, seconds=time.perf_counter() - started, log=child.stdout)


def packed_fixture(case, folder, tool):
    rng = random.Random(SEED)
    expected = {}
    inputs = folder / 'inputs'
    inputs.mkdir()
    solid = case == 'solid-7z'
    sizes = [4 * MIB] * 4 if solid else [20 * MIB, MIB]
    for i, size in enumerate(sizes):
        name = f'data-{i}.bin'
        with (inputs / name).open('wb') as stream:
            expected[name] = write_payload(stream, size, rng, solid)
    archive = '../sample.7z' if solid else '../sample.rar'
    if solid:
        flags = ['-t7z', '-m0=LZMA2', '-ms=on', '-mmt=1', '-mtc=off', '-mtm=off', '-mta=off']
    else:
        flags = ['-ma5', '-m0', '-s-', '-ep1', '-ts-', '-v8m', '-idq']
    args = ['a', *flags, archive, *expected]
    created = capture([tool, *args], inputs)
    if created['returncode']:
        raise ValueError(f"Fixture packer failed ({created['returncode']}): {created['log']}")
    if solid:
        listing = capture([tool, 'l', '-slt', archive], inputs)
        if listing['returncode'] or 'Solid = +' not in listing['log']:
            raise ValueError('Expected solid 7z fixture')
        parts = [folder / 'sample.7z']
    else:
        parts = sorted(folder.glob('sample.part*.rar'))
        if len(parts) < 2:
            raise ValueError('Expected multiple RAR volumes')
    return parts, expected, args


def verify_output(output, expected):
    observed = {path.relative_to(output).as_posix(): path for path in output.rglob('*') if path.is_file()}
    missing = sorted(expected.keys() - observed.keys())
    extra = sorted(observed.keys() - expected.keys())
    if missing or extra:
        raise ValueError(f'Output names differ; missing={missing}, extra={extra}')
    for name, record in expected.items():
        if observed[name].stat().st_size != record['bytes']:
            raise ValueError(f'Output size differs: {name}')
        if hash_file(observed[name]) != record['sha256']:
            raise ValueError(f'Output SHA-256 differs: {name}')


def verify_negative_tests(folder):
    output = folder / 'verify-test'
    output.mkdir()
    file = output / 'data.bin'
    file.write_bytes(b'correct')
    expected = {file.name: file_record(file)}
    verify_output(output, expected)
    checks = {}
    for label, contents, error in (
            ('missing', None, 'missing='), ('wrongSize', b'bad', 'size differs'),
            ('wrongHashSameSize', b'corrupt', 'SHA-256 differs')):
        if contents is None:
            file.unlink()
        else:
            file.write_bytes(contents)
        try:
            verify_output(output, expected)
        except ValueError as exc:
            if error not in str(exc):
                raise
            checks[label] = str(exc)
        else:
            raise ValueError(f'Verifier erroneously accepted {label}')
    return checks


def measure(command, folder, initial_allocation, env):
    samples = [(0, shutil.disk_usage(folder).free, initial_allocation)]
    stop = threading.Event()
    monitor_errors = []

    def sample():
        elapsed = time.perf_counter() - started
        samples.append((elapsed, shutil.disk_usage(folder).free, work_allocation(folder)))

    def watch():
        interval = SAMPLE_SECONDS
        try:
            while not stop.wait(interval):
                sampled_at = time.perf_counter()
                sample()
                interval = max(0, SAMPLE_SECONDS - (time.perf_counter() - sampled_at))
        except OSError as exc:
            monitor_errors.append(exc)

    started = time.perf_counter()
    with subprocess.Popen(command, cwd=folder, env=env, stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT) as child:
        monitor = threading.Thread(target=watch)
        monitor.start()
        try:
            log, _ = child.communicate()
            elapsed = time.perf_counter() - started
            _, memory = process_counters(int(child._handle))
        finally:
            stop.set()
            monitor.join()
    if monitor_errors:
        raise monitor_errors[0]
    sample()
    return dict(returncode=child.returncode, seconds=elapsed, log=log.decode('utf-8', errors='replace'),
                peakWorkingSetBytes=memory or None, samples=samples,
                peakVolumeUsedDeltaBytes=samples[0][1] - min(free for _, free, _ in samples),
                peakAdditionalJobBytes=max(used for _, _, used in samples if used is not None)
                - initial_allocation)


def commands(engine, mode, case, archive, keep_free=KEEP_FREE):
    max_space = mode == 'max-space'
    common_reserve = [] if keep_free is None else ['--keep-free', str(keep_free)]
    if engine == 'hatchzip':
        options = ['-o', 'out', *common_reserve]
        if not max_space:
            options.append('--keep-archive')
        return ['check', archive, *options], ['extract', archive, *options, *(['--yes'] if max_space else [])]
    options = ['-o', 'out', '--mode', mode, '--journal', 'job.journal', *common_reserve]
    if keep_free is not None:
        options.extend(['--workers', '1'])
    if max_space and case == 'split-rar':
        options.append('--rar-split')
    return ['plan', archive, *options], ['extract', archive, *options, *(['--yes'] if max_space else [])]


def run_trial(binary, engine, mode, case, parts, source, expected, root, keep_free=KEEP_FREE):
    with tempfile.TemporaryDirectory(dir=root, prefix='trial-') as scratch:
        folder = Path(scratch)
        names = list(source)
        for part in parts:
            shutil.copyfile(part, folder / part.name)
        if {name: file_record(folder / name) for name in names} != source:
            raise ValueError('Disposable source copy differs from the fixture')
        env = None
        if engine == 'hatchzip':
            state = folder / 'appdata'
            state.mkdir()
            env = dict(os.environ, LOCALAPPDATA=str(state), APPDATA=str(state))
        source_allocation = sum(shared_allocation(folder / name) for name in names)
        original_allocation = work_allocation(folder)
        if original_allocation is None:
            raise ValueError('Could not measure the initial fixture allocation')
        plan_args, extract_args = commands(engine, mode, case, names[0], keep_free)
        start_trial = time.perf_counter()
        plan = capture([binary, *plan_args], folder, env)
        row = dict(engine=engine, mode=mode, preflightArgs=plan_args, extractArgs=extract_args,
                   preflightSeconds=plan['seconds'], preflightExit=plan['returncode'],
                   preflightLog=plan['log'].replace(str(folder), '<trial>'), initialJobBytes=original_allocation,
                   sourceAllocatedBytesBefore=source_allocation)
        if engine == 'hatchzip':
            refused = plan['returncode'] == 3
        else:
            refused = plan['returncode'] in (3, 6, 7) or any(
                line.startswith('Refused:') for line in plan['log'].splitlines())
        if refused or plan['returncode']:
            row['status'] = 'refused' if refused else 'failed'
            if ((folder / 'out').exists() or (folder / 'job.journal').exists() or
                    {entry.name: file_record(entry) for entry in folder.iterdir() if entry.is_file()} != source):
                row.update(status='failed', error='Preflight changed the disposable workspace')
            row['endToEndSeconds'] = time.perf_counter() - start_trial
            return row
        extracted = measure([binary, *extract_args], folder, original_allocation, env)
        row.update(extractSeconds=extracted.pop('seconds'), extractExit=extracted.pop('returncode'),
                   extractLog=extracted.pop('log').replace(str(folder), '<trial>'), **extracted)
        row['totalCliSeconds'] = row['preflightSeconds'] + row['extractSeconds']
        started = time.perf_counter()
        sizes = {name: (folder / name).stat().st_size for name in names if (folder / name).is_file()}
        after_allocation = sum(shared_allocation(folder / name) for name in sizes)
        row.update(sourceBytesAfter=sizes, sourceAllocatedBytesAfter=after_allocation)
        try:
            if mode in ('safe', 'smart'):
                row['sourcePreserved'] = {name: file_record(folder / name) for name in sizes} == source
                if not row['sourcePreserved']:
                    raise ValueError(f'{mode} extraction altered the disposable source')
            if row['extractExit']:
                raise ValueError(f"Extraction exited with {row['extractExit']} after accepted preflight")
            if mode == 'max-space' and after_allocation >= source_allocation:
                raise ValueError('In-place extraction did not release source allocation')
            verify_output(folder / 'out', expected)
        except ValueError as exc:
            row.update(status='failed', error=str(exc))
        else:
            row.update(status='ok', verifiedFiles=len(expected))
        row['verifySeconds'] = time.perf_counter() - started
        row['endToEndSeconds'] = time.perf_counter() - start_trial
        return row


def summary(rows, order):
    result = {}
    for engine, mode in order:
        group = [row for row in rows if row['engine'] == engine and row['mode'] == mode]
        values = {metric: [row[metric] for row in group if row['status'] == 'ok' and row.get(metric) is not None]
                  for metric in METRICS}
        result[f'{engine}/{mode}'] = dict(
            counts={status: sum(row['status'] == status for row in group) for status in ('ok', 'refused', 'failed')},
            metrics={key: dict(samples=len(series), median=statistics.median(series),
                               minimum=min(series), maximum=max(series))
                     for key, series in values.items() if series})
    return result


def executable(name):
    if not name:
        return None
    found = shutil.which(name)
    if found:
        return Path(found).resolve()
    path = Path(name)
    return path.resolve() if path.is_file() else None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--baseline', required=True, help='ArcSafe Release CLI')
    parser.add_argument('--candidate', help='Optional second ArcSafe Release CLI')
    parser.add_argument('--hatchzip', help='Optional HatchZip executable or command on PATH')
    parser.add_argument('--seven-zip', help='7-Zip for the optional solid 7z fixture')
    parser.add_argument('--rar', help='RAR for the optional split RAR5 fixture')
    parser.add_argument('--work', required=True, type=Path, help='Existing local NTFS workspace')
    parser.add_argument('--output', required=True, type=Path, help='New JSON evidence file')
    parser.add_argument('--rounds', type=int, default=5)
    parser.add_argument('--expanded', action='store_true', help='Run optional fixtures instead of the quick suite')
    parser.add_argument('--case', action='append', choices=QUICK + EXPANDED + (LARGE_CASE,),
                        help='Run only this case (repeatable)')
    parser.add_argument('--mode', action='append', choices=('safe', 'max-space', 'smart'),
                        help='Run only this mode (repeatable); Smart is ArcSafe-only and must preserve the source')
    parser.add_argument('--tool-defaults', action='store_true',
                        help='Omit reserve and worker overrides; keep the source policy explicit')
    args = parser.parse_args()
    if sys.platform != 'win32' or args.rounds < 5:
        parser.error('A Windows NTFS workspace and at least five rounds are required')
    work = args.work.resolve(strict=True)
    volume = storage(work)
    free = shutil.disk_usage(work).free
    selected = args.case or (EXPANDED if args.expanded else QUICK)
    modes = list(dict.fromkeys(args.mode or ('safe', 'max-space')))
    keep_free = None if args.tool_defaults else KEEP_FREE
    # A large run holds the reference, a disposable input and, conservatively, the full output.
    budget = 3 * LARGE_BYTES if LARGE_CASE in selected else 1024 * MIB
    reserve_allowance = 2 * 1024 * MIB if keep_free is None else keep_free
    if not volume['fixed'] or volume['filesystem'] != 'NTFS' or free < budget + reserve_allowance:
        parser.error(f'Use fixed local NTFS with at least {(budget + reserve_allowance) / MIB:g} MiB free')
    output = args.output.resolve()
    output.parent.mkdir(parents=True, exist_ok=True)
    if output.exists():
        parser.error('The evidence file already exists; choose a new --output')
    binaries = {}
    tool_report = {}
    for name, value in [('baseline', args.baseline), ('candidate', args.candidate), ('hatchzip', args.hatchzip),
                        ('sevenZip', args.seven_zip), ('rar', args.rar)]:
        binary = executable(value)
        if binary is None:
            if name == 'baseline' or (name == 'candidate' and value):
                parser.error(f'{name} ArcSafe executable is unavailable')
            tool_report[name] = dict(status='unavailable' if value else 'not-requested')
            continue
        version_args = {'sevenZip': ['i'], 'rar': ['-?']}.get(name, ['--version'])
        version = capture([binary, *version_args])
        lines = [line.strip() for line in version['log'].splitlines() if line.strip()]
        tool_report[name] = dict(status='available', filename=binary.name, version=lines[0] if lines else None,
                                 sha256=hash_file(binary))
        binaries[name] = binary
    order = [(name, mode) for name in ('baseline', 'candidate', 'hatchzip') if name in binaries
             for mode in modes if name != 'hatchzip' or mode != 'smart']
    report = dict(seed=SEED, rounds=args.rounds, keepFreeBytes=keep_free,
                  configuration='tool-defaults' if args.tool_defaults else 'common-reserve',
                  sampleIntervalSeconds=SAMPLE_SECONDS,
                  sampleColumns=['seconds', 'volumeFreeBytes', 'jobFileAllocationBytes'],
                  cache='Normal OS cache; copied and hashed source before preflight, no cache flush',
                  hatchzipState='APPDATA and LOCALAPPDATA point inside each disposable HatchZip trial',
                  environment=dict(windows=platform.version(), python=platform.python_version(),
                                   zlib=zlib.ZLIB_RUNTIME_VERSION, architecture=platform.machine(),
                                   freeBytesAtStart=free, **volume), tools=tool_report, cases={})
    with tempfile.TemporaryDirectory(dir=work, prefix='p02-') as scratch:
        root = Path(scratch)
        report['negativeVerification'] = verify_negative_tests(root)
        for case in dict.fromkeys(selected):
            print(f'Running {case}', flush=True)
            folder = root / case
            folder.mkdir()
            packer = {'solid-7z': 'sevenZip', 'split-rar': 'rar'}.get(case)
            if packer and packer not in binaries:
                report['cases'][case] = dict(status='unavailable', missingTool=packer)
                continue
            if packer:
                parts, expected, pack_args = packed_fixture(case, folder, binaries[packer])
            else:
                parts, expected, pack_args = zip_fixture(case, folder)
            source = {part.name: file_record(part) for part in parts}
            rows = []
            for number in range(1, args.rounds + 1):
                ordered = order if number % 2 else reversed(order)
                for position, (name, mode) in enumerate(ordered, start=1):
                    row = run_trial(binaries[name], name, mode, case, parts, source, expected, root, keep_free)
                    rows.append(dict(round=number, position=position, **row))
                if case == LARGE_CASE:
                    print(f'{case}: completed round {number}/{args.rounds}', flush=True)
            if {part.name: file_record(part) for part in parts} != source:
                raise ValueError(f'Reference fixture was modified: {case}')
            report['cases'][case] = dict(source=source, expected=expected, packArgs=pack_args,
                                         runs=rows, summary=summary(rows, order))
            if case == LARGE_CASE:
                report['cases'][case]['seed'] = 41
            output.write_text(json.dumps(report, indent=2) + '\n', encoding='utf-8')
    output.write_text(json.dumps(report, indent=2) + '\n', encoding='utf-8')
    return int(any(row['status'] == 'failed' for case in report['cases'].values() for row in case.get('runs', [])))


if __name__ == '__main__':
    sys.exit(main())
