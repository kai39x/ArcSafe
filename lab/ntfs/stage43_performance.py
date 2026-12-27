"""Compare archive-preserving extraction on generated fixtures or exercise large-index resume."""

import argparse
import ctypes
from ctypes import wintypes
import hashlib
import json
from pathlib import Path
import random
import shutil
import statistics
import subprocess
import tempfile
import time
import zipfile

from adaptive import hash_file, status
from stage41_extreme import process_counters


def fixture(path, count, mixed):
    rng = random.Random(43)
    expected = {}
    with zipfile.ZipFile(path, 'x', allowZip64=True) as archive:
        for i in range(count):
            name = f'g{i // 512:04}/f{i:06}.bin'
            data = (rng.randbytes(16384) * 128 if mixed else rng.randbytes(64))
            info = zipfile.ZipInfo(name)
            info.compress_type = zipfile.ZIP_DEFLATED if mixed else zipfile.ZIP_STORED
            archive.writestr(info, data)
            expected[name] = hashlib.sha256(data).hexdigest()
    return expected


def verify(output, expected):
    seen = 0
    for path in output.rglob('*'):
        if path.is_file():
            name = path.relative_to(output).as_posix()
            if hash_file(path) != expected[name]:
                raise ValueError(f'Incorrect output {name}')
            seen += 1
    if seen != len(expected):
        raise ValueError(f'Expected {len(expected)} outputs, found {seen}')


def measure(command, log, stop_file=None):
    start = time.perf_counter()
    with log.open('wb') as stream, subprocess.Popen(command, stdout=stream, stderr=stream) as child:
        if stop_file is not None:
            while child.poll() is None and not stop_file.exists():
                time.sleep(0.05)
            if child.poll() is not None:
                raise RuntimeError(f'Process exited before interruption. See {log}')
            child.kill()
        code = child.wait()
        elapsed = time.perf_counter() - start
        cpu, peak = process_counters(int(child._handle))
        counters = (ctypes.c_uint64 * 6)()
        if not ctypes.windll.kernel32.GetProcessIoCounters(wintypes.HANDLE(child._handle), ctypes.byref(counters)):
            raise ctypes.WinError()
    if code and stop_file is None:
        raise RuntimeError(f'{command[0]} exited with {code}: {log.read_bytes()[-1500:]!r}')
    return dict(seconds=elapsed, cpuSeconds=cpu, peakWorkingSetBytes=peak, exit=code,
                processReadOperations=counters[0], processWriteOperations=counters[1])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--cli', required=True, type=Path)
    parser.add_argument('--baseline', type=Path)
    parser.add_argument('--evidence', required=True, type=Path)
    parser.add_argument('--work', required=True, type=Path)
    parser.add_argument('--phase42', type=Path, help='Additional historical ArcSafe CLI for extraction comparisons')
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--paired-small', action='store_true',
                      help='Eight paired 512-file comparisons alternating which build runs first')
    mode.add_argument('--many', type=int)
    mode.add_argument('--replay', type=Path, help='Compare read-only status on an existing journal')
    args = parser.parse_args()
    if args.many is None and args.baseline is None:
        parser.error('--baseline is required for comparisons')
    if args.many is not None and args.many < 2:
        parser.error('--many requires at least two files')
    cli = args.cli.resolve(strict=True)
    evidence = args.evidence.resolve()
    evidence.mkdir(parents=True, exist_ok=False)
    report = {'cliSha256': hash_file(cli)}
    with tempfile.TemporaryDirectory(dir=args.work.resolve(), prefix='stage43-') as temp:
        root = Path(temp)
        source = root / 'sample.zip'
        if args.replay:
            journal = args.replay.resolve(strict=True)
            before = hash_file(journal)
            runs = []
            reference = None
            for build in ['baseline', 'phase43', 'phase43', 'baseline', 'baseline', 'phase43']:
                exe = args.baseline.resolve(strict=True) if build == 'baseline' else cli
                log = root / 'status.txt'
                run = measure([exe, 'status', journal], log)
                current = log.read_text(encoding='utf8')
                if reference is not None and reference != current:
                    raise ValueError('Builds reported different journal status')
                reference = current
                runs.append(dict(build=build, binarySha256=hash_file(exe), **run))
            assert before == hash_file(journal)
            report.update(journalSha256=before, bytes=journal.stat().st_size, status=reference, runs=runs)
        elif args.paired_small:
            expected = fixture(source, 512, False)
            before = hash_file(source)
            runs = []
            for pair in range(8):
                order = [('baseline', args.baseline), ('candidate', cli)]
                if pair % 2:
                    order.reverse()
                for build, exe in order:
                    with tempfile.TemporaryDirectory(dir=root) as directory:
                        out = Path(directory) / 'out'
                        run = measure([exe, 'extract', source, '-o', out, '--workers', '4'],
                                      Path(directory) / 'trace.txt')
                        verify(out, expected)
                        assert hash_file(source) == before
                        runs.append(dict(pair=pair + 1, build=build, binarySha256=hash_file(exe), **run))
            report.update(sourceSha256=before, verifiedFiles=len(expected), runs=runs)
        elif args.many:
            expected = fixture(source, args.many, False)
            before = hash_file(source)
            out = root / 'out'
            journal = root / 'out.arcsafe-journal'
            report['interrupted'] = measure([cli, 'extract', source, '-o', out],
                evidence / 'initial.txt', out / list(expected)[min(999, args.many - 2)])
            checkpoint = status(cli, journal)
            assert 0 < checkpoint['completed'] < args.many
            report['checkpoint'] = checkpoint
            report['resume'] = measure([cli, 'resume', journal], evidence / 'resume.txt')
            assert status(cli, journal)['done'] and hash_file(source) == before
            verify(out, expected)
            report.update(sourceSha256=before, verifiedFiles=len(expected),
                manifestSha256=hashlib.sha256(json.dumps(expected, sort_keys=True).encode()).hexdigest())
        else:
            bins = {'ArcSafe': cli, 'baseline': args.baseline.resolve(strict=True),
                    'HatchZip': Path(shutil.which('hatchzip')),
                    '7-Zip': Path('C:/Program Files/7-Zip/7z.exe'),
                    'WinRAR': Path('C:/Program Files/WinRAR/WinRAR.exe')}
            if args.phase42:
                bins['phase42'] = args.phase42.resolve(strict=True)
            report['binarySha256'] = {k: hash_file(v) for k, v in bins.items()}
            for case, count, mixed in [('deflate', 32, True), ('small', 512, False)]:
                expected = fixture(source, count, mixed)
                before = hash_file(source)
                runs = {tool: [] for tool in bins}
                for repeat in range(3):
                    order = list(bins)
                    offset = 2 * repeat
                    for tool in order[offset:] + order[:offset]:
                        with tempfile.TemporaryDirectory(dir=root) as job:
                            out = Path(job) / 'out'
                            exe = bins[tool]
                            if tool in ('ArcSafe', 'baseline', 'phase42'):
                                cmd = [exe, 'extract', source, '-o', out, '--workers', '4']
                            elif tool == 'HatchZip':
                                cmd = [exe, 'extract', '--keep-archive', source, '-o', out]
                            elif tool == '7-Zip':
                                cmd = [exe, 'x', '-y', f'-o{out}', source]
                            else:
                                cmd = [exe, 'x', '-y', '-ibck', '-inul', source, str(out) + '\\']
                            result = measure(cmd, Path(job) / 'log.txt')
                            verify(out, expected)
                            assert hash_file(source) == before
                            runs[tool].append(result)
                report[case] = dict(sourceSha256=before, verifiedFiles=count, runs=runs,
                    medianSeconds={k: statistics.median(r['seconds'] for r in v) for k, v in runs.items()})
                source.unlink()
        (evidence / 'result.json').write_text(json.dumps(report, indent=2) + '\n', encoding='utf8')


if __name__ == '__main__':
    main()
