"""Measure a bounded P32 subset on the unpacked CLI, or audit the recorded pairs."""
import argparse
import json
import os
from pathlib import Path
import shutil
from statistics import median
import tempfile
from zipfile import ZipFile

from p31_audit import FIELDS, OUT
from p31_compare import HASHES, fixture, p, require

EVIDENCE = OUT.parent / 'P32'
ROOT = Path('target/p32')
TRIALS = [('text', 'safe', None), ('text', 'safe', p.KEEP_FREE),
          ('stored', 'max-space', p.KEEP_FREE), ('deflate', 'max-space', p.KEEP_FREE),
          ('small-files', 'max-space', p.KEEP_FREE)]
PAIRS = 10


def manifest(path):
    return {name: sha for sha, name in (s.split() for s in path.read_text().splitlines())}


def check_package(root):
    ((name, sha),) = manifest(EVIDENCE / 'SHA256SUMS.txt').items()
    payload = manifest(EVIDENCE / 'payload.txt')
    docs = [Path(n) for n in ('LICENSE-MIT', 'LICENSE-APACHE', 'docs/WINDOWS-ar.md')]
    require(set(payload) == {'arcsafe.exe', 'arcsafe-gui.exe'}, 'Unexpected executable list')
    require(p.hash_file(root / name) == sha, 'ZIP digest differs')
    with ZipFile(root / name) as z:
        names = [*payload, 'SHA256SUMS.txt', *(f.name for f in docs)]
        require(sorted(z.namelist()) == sorted(names) and z.testzip() is None, 'Invalid ZIP')
        for f in docs:
            require(z.read(f.name) == f.read_bytes(), f.name)
        folder = root / 'unpacked'
        for item in names:
            require(z.read(item) == (folder / item).read_bytes(), item)
        require(manifest(folder / 'SHA256SUMS.txt') == payload, 'Manifest differs')
        for item, digest in payload.items():
            require(p.hash_file(folder / item) == digest, item)
    return folder / 'arcsafe.exe'


def order(pair):
    return ('arcsafe', 'hatchzip') if pair % 2 else ('hatchzip', 'arcsafe')


def measure(path, fixtures):
    root = ROOT.resolve(strict=True)
    require(p.storage(root) == dict(filesystem='NTFS', fixed=True), 'Use fixed NTFS')
    hatchzip = shutil.which('hatchzip.exe')
    require(hatchzip is not None, 'HatchZip is required on PATH')
    bins = {'arcsafe': check_package(root), 'hatchzip': Path(hatchzip).resolve()}
    require(p.hash_file(bins['hatchzip']) == HASHES['hatchzip'], 'Wrong HatchZip')
    os.environ.pop('ARCSAFE_TIMINGS', None)
    os.environ.pop('HATCHZIP_PASSWORD', None)
    with path.open('x', encoding='utf8') as out:
        for case, mode, reserve in TRIALS:
            ref = fixtures[case]
            with tempfile.TemporaryDirectory(dir=root) as tmp:
                parts, expected, _ = fixture(case, Path(tmp))
                source = {f.name: p.file_record(f) for f in parts}
                require(source == ref['source'] and expected == ref['expected'], case)
                for pair in range(1, PAIRS + 1):
                    for key in order(pair):
                        require(shutil.disk_usage(root).free >= 8 * 1024**3, 'Headroom')
                        r = p.run_trial(bins[key], key, mode, case, parts, source, expected, root, reserve)
                        require(r['status'] == 'ok', r.get('error', r['status']))
                        args = ref['commands'][f'{key}/{mode}/{reserve or "default"}']
                        require(args == [r['preflightArgs'], r['extractArgs']], 'Command drift')
                        samples = r['samples']
                        require(samples[0][2] is not None and samples[-1][2] is not None, 'Endpoints')
                        r.update(case=case, pair=pair, reserve=reserve, build=key,
                                 sha256=p.hash_file(bins[key]), sampleCount=len(samples),
                                 missed=sum(s[2] is None for s in samples))
                        print(json.dumps({k: r.get(k) for k in (*FIELDS, 'sha256')}), file=out, flush=True)
                    print(case, mode, reserve, pair, flush=True)
                require({f.name: p.file_record(f) for f in parts} == source, 'Source changed')


def audit(path, fixtures):
    digests = {'arcsafe': manifest(EVIDENCE / 'payload.txt')['arcsafe.exe'],
               'hatchzip': HASHES['hatchzip']}
    require(manifest(EVIDENCE / 'frozen.txt') == manifest(EVIDENCE / 'payload.txt'),
            'Recovery and timing payloads differ')
    rows = iter(map(json.loads, path.read_text(encoding='utf8').splitlines()))
    summary = []
    for case, mode, reserve in TRIALS:
        times = {k: [] for k in digests}
        for pair in range(1, PAIRS + 1):
            for key in order(pair):
                r = next(rows)
                require((r['case'], r['mode'], r['reserve'], r['pair'], r['build']) ==
                        (case, mode, reserve, pair, key), 'Unexpected order')
                require(r['sha256'] == digests[key] and r['preflightExit'] == r['extractExit'] == 0
                        and r['verifiedFiles'] == len(fixtures[case]['expected']), 'Identity or result')
                before, after = r['sourceAllocatedBytesBefore'], r['sourceAllocatedBytesAfter']
                require((r['sourcePreserved'] and before == after) if mode == 'safe'
                        else before > after, 'Source policy')
                require(all(r[k] >= 0 for k in p.METRICS) and r['peakWorkingSetBytes'] > 0
                        and 0 <= r['missed'] <= r['sampleCount'] - 2, 'Missing measurement')
                times[key].append(r['extractSeconds'])
        a, h = times['arcsafe'], times['hatchzip']
        wins = sum(x < y for x, y in zip(a, h, strict=True))
        losses = sum(x > y for x, y in zip(a, h, strict=True))
        summary.append(dict(case=case, mode=mode, reserve=reserve, faster=wins,
                            seconds={k: [min(v), median(v), max(v)] for k, v in times.items()},
                            decision='arcsafe' if wins >= 8 and median(a) <= .95 * median(h)
                            else 'hatchzip' if losses >= 8 and median(h) <= .95 * median(a)
                            else 'open'))
    require(next(rows, None) is None, 'Extra records')
    print(json.dumps(summary, indent=2))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--measure', type=Path, help='Run on fresh copies and write a new JSONL file')
    args = parser.parse_args()
    refs = json.loads((OUT / 'fixtures.json').read_text(encoding='utf8'))['fixtures']
    if args.measure:
        measure(args.measure, refs)
    audit(args.measure or EVIDENCE / 'runs.jsonl', refs)
