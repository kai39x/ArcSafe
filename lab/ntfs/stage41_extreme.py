"""Measure Max-Space on a disposable ZIP64, including a process-kill recovery."""

import argparse
import ctypes
from ctypes import wintypes
import hashlib
import json
import lzma
from pathlib import Path
import random
import re
import shutil
import struct
import subprocess
import tempfile
import time
import zipfile
from unittest.mock import patch

from adaptive import hash_file, status
from hole_punch import StandardInfo, allocation


GIB = 1024**3
MIB = 1024**2

KERNEL = ctypes.WinDLL('kernel32', use_last_error=True)
KERNEL.CreateFileW.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD,
                               ctypes.c_void_p, wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE]
KERNEL.CreateFileW.restype = wintypes.HANDLE
KERNEL.GetFileInformationByHandleEx.argtypes = [wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD]
KERNEL.GetFileInformationByHandleEx.restype = wintypes.BOOL
KERNEL.CloseHandle.argtypes = [wintypes.HANDLE]
KERNEL.CloseHandle.restype = wintypes.BOOL


class MemoryCounters(ctypes.Structure):
    _fields_ = [('cb', wintypes.DWORD), ('faults', wintypes.DWORD)] + [
        (name, ctypes.c_size_t) for name in (
            'peak_working_set', 'working_set', 'peak_paged', 'paged',
            'peak_nonpaged', 'nonpaged', 'pagefile', 'peak_pagefile')]


class FastZipLzma(zipfile.LZMACompressor):
    def _init(self):
        options = {'id': lzma.FILTER_LZMA1, 'dict_size': 65536, 'preset': 0, 'nice_len': 16, 'depth': 4}
        props = lzma._encode_filter_properties(options)
        self._comp = lzma.LZMACompressor(lzma.FORMAT_RAW, filters=[options])
        return struct.pack('<BBH', 9, 4, len(props)) + props


def process_counters(handle):
    query = ctypes.WinDLL('psapi', use_last_error=True).GetProcessMemoryInfo
    query.argtypes = [wintypes.HANDLE, ctypes.POINTER(MemoryCounters), wintypes.DWORD]
    query.restype = wintypes.BOOL
    mem = MemoryCounters()
    mem.cb = ctypes.sizeof(mem)
    memory = mem.peak_working_set if query(handle, ctypes.byref(mem), mem.cb) else 0
    times = ctypes.WinDLL('kernel32', use_last_error=True).GetProcessTimes
    times.argtypes = [wintypes.HANDLE] + [ctypes.POINTER(wintypes.FILETIME)] * 4
    times.restype = wintypes.BOOL
    fields = [wintypes.FILETIME() for _ in range(4)]
    cpu = 0
    if times(handle, *map(ctypes.byref, fields)):
        cpu = sum((field.dwHighDateTime << 32) + field.dwLowDateTime for field in fields[2:]) / 1e7
    return cpu, memory


def make_zip(path, stored_size, compressed_size, codec, append=False):
    rng = random.Random(41)
    data = rng.randbytes(8 * MIB)
    lines = [f'2026-12-22 INFO object={rng.randrange(1 << 28):08x} result=stored\n'.encode() for _ in range(384)]
    pattern = b''.join(lines)
    expected = {}
    with zipfile.ZipFile(path, 'a' if append else 'w', allowZip64=True) as bundle:
        for name, size, method in [
            ('events.log', compressed_size, codec),
            ('objects.bin', stored_size, zipfile.ZIP_STORED),
        ]:
            if not size:
                continue
            info = zipfile.ZipInfo(name)
            info.compress_type = method
            info._compresslevel = 1
            digest = hashlib.sha256()
            with bundle.open(info, 'w', force_zip64=True) as stream:
                while size:
                    block = data
                    if method != zipfile.ZIP_STORED:
                        # Text with varying identifiers between repetitions.
                        block = (pattern * (len(data) // len(pattern))) + rng.randbytes(4096)
                    block = block[:size]
                    stream.write(block)
                    digest.update(block)
                    size -= len(block)
            expected[name] = digest.hexdigest()
    return expected


def shared_allocation(path):
    # A metadata-only handle that permits readers, writers and publishers.
    handle = KERNEL.CreateFileW(str(path), 0x80, 7, None, 3, 0, None)
    if handle == ctypes.c_void_p(-1).value:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        info = StandardInfo()
        if not KERNEL.GetFileInformationByHandleEx(handle, 1, ctypes.byref(info), ctypes.sizeof(info)):
            raise ctypes.WinError(ctypes.get_last_error())
        return info.allocation
    finally:
        KERNEL.CloseHandle(handle)


def work_allocation(directory):
    total = 0
    try:
        for path in directory.rglob('*'):
            if path.is_file():
                total += shared_allocation(path)
    except (FileNotFoundError, PermissionError):
        return None
    return total


def measure(command, directory, archive, log, interrupt=False, track_work=False, stop_after_growth=False):
    initial = shutil.disk_usage(directory).free
    available = initial
    cpu, ram = 0, 0
    start = time.monotonic()
    original_allocation = allocation(archive)
    original_length = archive.stat().st_size
    initial_work = work_allocation(directory) if track_work else None
    peak_work = initial_work
    work_samples = 0
    killed = False
    with log.open('wb') as trace, subprocess.Popen(command, stdout=trace, stderr=subprocess.STDOUT) as child:
        while child.poll() is None:
            available = min(available, shutil.disk_usage(directory).free)
            if track_work and (used := work_allocation(directory)) is not None:
                peak_work = max(peak_work, used)
                work_samples += 1
                if stop_after_growth and used - initial_work >= 64 * MIB:
                    child.kill()
                    killed = True
                    break
            child_cpu, child_ram = process_counters(int(child._handle))
            cpu, ram = max(cpu, child_cpu), max(ram, child_ram)
            if interrupt:
                try:
                    freed = original_allocation - allocation(archive)
                    if freed >= 16 * MIB and archive.stat().st_size == original_length:
                        child.kill()
                        killed = True
                        break
                except PermissionError:
                    pass
            time.sleep(0.1)
        code = child.wait(timeout=30)
        io_counts = (ctypes.c_uint64 * 6)()
        if not KERNEL.GetProcessIoCounters(wintypes.HANDLE(child._handle), ctypes.byref(io_counts)):
            raise ctypes.WinError()
        child_cpu, child_ram = process_counters(int(child._handle))
        cpu, ram = max(cpu, child_cpu), max(ram, child_ram)
    elapsed = time.monotonic() - start
    available = min(available, shutil.disk_usage(directory).free)
    after = allocation(archive) if archive.exists() else 0
    result = {'exit': code, 'stoppedByHarness': killed, 'seconds': elapsed, 'cpuSeconds': cpu,
            'meanCpuPercentOfOneCore': 100 * cpu / elapsed, 'peakWorkingSetBytes': ram,
            'initialAvailableBytes': initial, 'sampledPeakExtraBytes': max(0, initial - available),
            'sourceAllocationBeforeBytes': original_allocation,
            'sourceAllocationAfterBytes': after, 'physicalBytesReclaimed': original_allocation - after}
    result.update(processReadOperations=io_counts[0], processWriteOperations=io_counts[1],
                  processReadBytes=io_counts[3], processWriteBytes=io_counts[4])
    if track_work:
        after_work = work_allocation(directory)
        result.update(initialJobFileAllocation=initial_work, finalJobFileAllocation=after_work,
                      jobAllocationSamples=work_samples,
                      sampledPeakAdditionalJobFileAllocation=max(peak_work, after_work) - initial_work)
    return result


def plan(command, log):
    result = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
                            encoding='utf8', errors='replace')
    log.write_text(result.stdout, encoding='utf8')
    if result.returncode:
        raise RuntimeError(result.stdout)
    return result.stdout


def verify(output, expected):
    assert {p.name: hash_file(p) for p in output.iterdir()} == expected


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--cli', type=Path, required=True)
    parser.add_argument('--work', type=Path, required=True)
    parser.add_argument('--evidence', type=Path, required=True)
    parser.add_argument('--stored-gib', type=float, required=True)
    parser.add_argument('--extra-output-gib', type=float, default=0)
    parser.add_argument('--codec', choices=('deflate', 'lzma'), default='deflate')
    parser.add_argument('--compressed-prefix', type=Path,
                        help='Copy a verified compressed-only fixture before appending Stored data')
    parser.add_argument('--headroom-gib', type=float, required=True)
    parser.add_argument('--skip-impossible-probe', action='store_true')
    parser.add_argument('--disposable-only', action='store_true',
                        help='Consume the generated fixture directly without retaining a comparison copy')
    parser.add_argument('--skip-input-hash', action='store_true',
                        help='Skip the separate source SHA-256 pass for an uninterrupted, disposable fixture')
    parser.add_argument('--interruptions', type=int, choices=(1, 2), default=1)
    parser.add_argument('--uninterrupted', action='store_true',
                        help='Measure one extraction and verify the final output hashes')
    parser.add_argument('--compare-only', action='store_true',
                        help='Run the supplied tools and ArcSafe once each, without a keep-free floor')
    parser.add_argument('--peer-recovery', action='store_true',
                        help='Terminate each supplied comparison tool during extraction and retry')
    parser.add_argument('--seven-zip', type=Path)
    parser.add_argument('--hatchzip', type=Path)
    parser.add_argument('--winrar', type=Path)
    parser.add_argument('--baseline', type=Path, help='Previous ArcSafe CLI for --compare-only')
    parser.add_argument('--candidate-first', action='store_true', help='Reverse the ArcSafe pair in a repeated comparison')
    args = parser.parse_args()
    if args.candidate_first and not args.baseline:
        parser.error('--candidate-first requires --baseline')
    if args.baseline and (not args.compare_only or args.peer_recovery):
        parser.error('--baseline requires --compare-only without peer recovery')
    cli = args.cli.resolve(strict=True)
    work = args.work.resolve(strict=True)
    evidence = args.evidence.resolve()
    evidence.mkdir(parents=True, exist_ok=False)
    stored, extra, headroom = [int(value * GIB) for value in (
        args.stored_gib, args.extra_output_gib, args.headroom_gib)]
    if args.disposable_only and (args.hatchzip or args.seven_zip or args.winrar or args.compare_only or args.peer_recovery):
        parser.error('--disposable-only is incompatible with comparison tools')
    if args.skip_input_hash and not (args.disposable_only and args.skip_impossible_probe and args.uninterrupted):
        parser.error('--skip-input-hash requires a disposable uninterrupted run without an impossible-space probe')
    # The workspace holds one template and one active extraction at a time.
    assert shutil.disk_usage(work).free >= stored + extra + GIB + (0 if args.disposable_only else stored)
    with tempfile.TemporaryDirectory(prefix='phase41-', dir=work) as scratch:
        root = Path(scratch)
        reference = root / 'reference.zip'
        codec = {'deflate': zipfile.ZIP_DEFLATED, 'lzma': zipfile.ZIP_LZMA}[args.codec]
        if args.compressed_prefix:
            prefix = args.compressed_prefix.resolve(strict=True)
            meta = json.loads(prefix.with_suffix('.json').read_text(encoding='utf8'))
            assert meta['archiveSha256'] == hash_file(prefix)
            with zipfile.ZipFile(prefix) as bundle:
                assert bundle.namelist() == ['events.log']
                entry = bundle.getinfo('events.log')
                assert entry.file_size == extra and entry.compress_type == codec
            shutil.copyfile(prefix, reference)
            expected = dict(meta['outputSha256'])
            expected.update(make_zip(reference, stored, 0, codec, append=True))
        else:
            with patch.object(zipfile, 'LZMACompressor', FastZipLzma):
                expected = make_zip(reference, stored, extra, codec)
        reference_hash = None if args.skip_input_hash else hash_file(reference)
        results = {'archiveBytes': reference.stat().st_size, 'archiveSha256': reference_hash,
                   'outputBytes': stored + extra, 'outputSha256': expected,
                   'arcSafeBinarySha256': hash_file(cli), 'logicalHeadroomBytes': headroom}
        print('Generated ZIP64', results['archiveBytes'], 'output', stored + extra, flush=True)
        engines = [('arcsafe', None if args.compare_only or args.peer_recovery else cli),
                               ('arcsafe_baseline', args.baseline),
                               ('arcsafe_benchmark', cli if not args.peer_recovery and (args.compare_only or args.hatchzip or args.seven_zip or args.winrar) else None),
                               ('hatchzip', args.hatchzip), ('7zip', args.seven_zip), ('winrar', args.winrar)]
        if args.candidate_first:
            engines[1], engines[2] = engines[2], engines[1]
        for engine, binary in engines:
            if binary is None:
                continue
            with tempfile.TemporaryDirectory(prefix=engine + '-', dir=root) as active:
                folder = Path(active)
                target = folder / 'fixture.zip'
                archive = reference.rename(target) if args.disposable_only else Path(shutil.copyfile(reference, target))
                output = folder / 'out'
                if not args.disposable_only:
                    assert hash_file(archive) == reference_hash
                print('Running', engine, flush=True)
                if engine == 'arcsafe':
                    floor = shutil.disk_usage(folder).free - headroom
                    journal = folder / 'case.arcsafe-journal'
                    common = [archive, '-o', output, '--journal', journal, '--mode', 'max-space']
                    if not args.skip_impossible_probe:
                        too_low = shutil.disk_usage(folder).free - min(stored, max(16 * MIB, extra // 2))
                        refused = plan([cli, 'plan', *common, '--keep-free', str(too_low)], evidence / 'refused.txt')
                        assert 'Insufficient free space' in refused
                        refused_extract = measure([cli, 'extract', *common, '--keep-free', str(too_low), '--yes'],
                                                  folder, archive, evidence / 'refused-extract.txt')
                        assert refused_extract['exit'] != 0 and hash_file(archive) == reference_hash
                        assert not output.exists() and not journal.exists()
                    if args.uninterrupted:
                        log = evidence / 'arcsafe-extract.txt'
                        run = measure([cli, 'extract', *common, '--keep-free', str(floor), '--yes'],
                                      folder, archive, log, track_work=True)
                        review = log.read_text(encoding='utf8')
                        assert run['exit'] == 0, review[-3000:]
                        assert run['jobAllocationSamples'] > 0
                        assert run['sampledPeakAdditionalJobFileAllocation'] <= headroom, run
                        checked = plan([cli, 'status', journal], evidence / 'arcsafe-status.txt')
                        assert 'Finished: true' in checked, checked
                        peak = int(re.search(r'Estimated peak additional space: (\d+)', review)[1])
                        results[engine] = {'minimumEstimatedBytesExcludingKeepFree': peak - floor,
                                           'run': run}
                        verify(output, expected)
                        results[engine]['sha256Verified'] = True
                        (evidence / 'result.json').write_text(json.dumps(results, indent=2) + '\n', encoding='utf8')
                        continue
                    if not args.disposable_only:
                        review = plan([cli, 'plan', *common, '--keep-free', str(floor)], evidence / 'arcsafe-plan.txt')
                    strategy = 'Streaming and whole-member release' if extra and args.codec == 'lzma' else 'Member streaming'
                    first = measure([cli, 'extract', *common, '--keep-free', str(floor), '--yes'],
                                    folder, archive, evidence / 'arcsafe-stopped.txt', interrupt=True)
                    if args.disposable_only:
                        review = (evidence / 'arcsafe-stopped.txt').read_text(encoding='utf8')
                    assert f'Release strategy: {strategy}' in review, review
                    peak = int(re.search(r'Estimated peak additional (?:bytes|space): (\d+)', review)[1])
                    assert first['stoppedByHarness'] and not (output / 'objects.bin').exists(), first
                    checkpoint = status(cli, journal)
                    assert checkpoint['completed'] == 0 and checkpoint['streamOutputBytes'] < stored, checkpoint
                    (evidence / 'interruption-checkpoint.json').write_text(json.dumps(checkpoint, indent=2) + '\n', encoding='utf8')
                    print('Stopped after releasing', first['physicalBytesReclaimed'], 'bytes', flush=True)
                    second = None
                    if args.interruptions == 2:
                        second = measure([cli, 'resume', journal, '--yes'], folder, archive,
                                         evidence / 'arcsafe-stopped-again.txt', interrupt=True)
                        assert second['stoppedByHarness'] and not (output / 'objects.bin').exists(), second
                        later = status(cli, journal)
                        assert checkpoint['streamOutputBytes'] < later['streamOutputBytes'] < stored, later
                        (evidence / 'second-checkpoint.json').write_text(json.dumps(later, indent=2) + '\n', encoding='utf8')
                    resumed = measure([cli, 'resume', journal, '--yes'], folder, archive, evidence / 'arcsafe-resume.txt')
                    assert resumed['exit'] == 0 and status(cli, journal)['done'], resumed
                    results[engine] = {'minimumEstimatedBytesExcludingKeepFree': peak - floor,
                                       'interruptionCheckpoint': checkpoint, 'interruptedRun': first,
                                       'secondInterruption': second, 'resumeRun': resumed, 'resumeVerified': True}
                else:
                    if engine in ('arcsafe_benchmark', 'arcsafe_baseline'):
                        command = [binary, 'extract', archive, '-o', output, '--mode', 'max-space', '--yes']
                    elif engine == 'hatchzip':
                        plan([binary, 'check', archive], evidence / 'hatchzip-plan.txt')
                        command = [binary, 'extract', '-y', archive, '-o', output]
                    elif engine == 'winrar':
                        command = [binary, 'x', '-y', '-ibck', '-inul', archive, str(output) + '\\']
                    else:
                        command = [binary, 'x', '-y', f'-o{output}', archive]
                    stopped = None
                    if args.peer_recovery:
                        stopped = measure(command, folder, archive, evidence / (engine + '-stopped.txt'),
                                          track_work=True, stop_after_growth=True)
                        assert stopped['stoppedByHarness'], stopped
                        assert not all((output / name).is_file() and hash_file(output / name) == digest
                                       for name, digest in expected.items()), 'Interruption occurred after all outputs were ready'
                        if engine == '7zip':
                            command.insert(2, '-aoa')
                    results[engine] = measure(command, folder, archive, evidence / (engine + '.txt'), track_work=True)
                    results[engine]['binarySha256'] = hash_file(Path(command[0]))
                    if stopped is not None:
                        results[engine]['interruption'] = stopped
                    assert results[engine]['exit'] == 0, results[engine]
                verify(output, expected)
                results[engine]['sha256Verified'] = True
                (evidence / 'result.json').write_text(json.dumps(results, indent=2) + '\n', encoding='utf8')
        if not args.disposable_only:
            assert hash_file(reference) == reference_hash
    print('Verified and cleaned up disposable fixtures', flush=True)


if __name__ == '__main__':
    main()
