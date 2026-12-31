"""Audit P24 raw CLI comparisons, profiles and interrupted jobs."""
import json
from pathlib import Path
from statistics import median
import sys

from p21_check import read, require
from p24_recovery import POINTS


def compare(rows):
    metrics = {}
    for key in ('seconds', 'peakAdditionalJobBytes', 'peakVolumeUsedDeltaBytes', 'peakWorkingSetBytes'):
        values = [[r[key] for r in rows if r['build'] == i] for i in range(2)]
        metrics[key] = [[median(v), min(v), max(v)] for v in values]
        if key == 'seconds':
            metrics['wins'] = sum(b < a for a, b in zip(*values))
            metrics['reduction'] = 100 * (1 - median(values[1]) / median(values[0]))
    return metrics


def main(root):
    def load(name):
        return [json.loads(line) for line in (root / (name + '.jsonl')).read_text(
            encoding='utf8').splitlines()]

    header, *jobs = load('recovery')
    old, base, trial = header['builds']
    require([x['sha256'] for x in (old, base, trial)] == [
        '9111a52f5cf4cfd22f9f5ca135aef7b63d250003636e4106e127c39978cc9d71',
        'a713e7382f35a278c35585344a7e2a7c04fb6fdb02c427e62a135024641d9228',
        '67329ebb615af74ff0ed78abc7ac2918799aaae8ab32e42c0b34d47a91f5062a'
    ], 'builds')
    require([(r['index'], r['point'], r['checked']) for r in jobs[:len(POINTS)]] ==
            [(i, p, POINTS[:i+1].count('Truncated')) for i, p in enumerate(POINTS)], 'callbacks')
    require(len(jobs) == len(POINTS)+12 and all(r['verified'] == 2 for r in jobs[:-6]), 'replays')
    require([r['refused_change'] for r in jobs[-12:-9]] == ['source', 'output', 'output'], 'changes')
    require([(r['writer'], r['reader']) for r in jobs[-9:-6]] == [
        ('arcsafe.exe', 'p24.exe'), ('p22.exe', 'p24.exe'), ('p24.exe', 'p22.exe')], 'versions')
    for group in (jobs[-6:-3], jobs[-3:]):
        between, pressure, limit = group
        for refusal, field in [(between['between'], 'available'), (pressure['pressure']['stop'], 'free')]:
            require(refusal['exit'] == 3 and refusal[field] < refusal['reserve'], 'pressure')
        require(limit['headroom'] == jobs[-1]['headroom'] and
                [r['exit'] for r in limit['headroom']['trials']] == [3, 0], 'headroom')
    cases = {}
    targets = {'target', 'reserve'}
    traces = read(root / 'profile.jsonl', [base, trial], cases)
    require(traces.keys() == targets, 'trace coverage')
    for case, rows in traces.items():
        require(cases[case]['archive']['sha256'] ==
                '54a36c9890ed547de5f5b2ac7da9a4478b6baa1077662260ae1506129d434a47', case)
        for row in rows:
            counts = row['profile']['counters']
            require(counts['sample_before_truncate'] == counts['synced_releases'] == 512, case)
        a, b = [r['profile']['stages'] for r in rows]
        for name in ('space_check', 'directory_sync', 'journal_sync', 'stage_sync', 'source_sync',
                     'verify_output', 'verify_source', 'stage_write', 'source_read', 'source_mutation'):
            for field in ('calls', 'bytes'):
                require(a[name][field] == b[name][field], (case, name, field))
    device, *attempts = load('threshold')
    require(device['builds'] == [base, trial] and (300 << 20) < device['total'] <= (384 << 20),
            'VHD size and binaries')
    expected = [(reserve, 19648512 + (reserve or 0) + delta, build, 3 if delta else 0)
                for reserve in (None, 256 << 20) for delta in (-4096, 0)
                for build in (['p22.exe', 'p24.exe'] if delta else ['p24.exe', 'p22.exe'])]
    require([(a['reserve'], a['start'], a['build'], a['exit']) for a in attempts] == expected,
            'threshold coverage')
    require(all(a['archive'] == cases['target']['archive'] and
                a['verified'] == (0 if a['exit'] else 512) and
                a['after'] >= (a['reserve'] or 0) for a in attempts), 'threshold outcomes')
    results = {}
    for name, reference, expected in [
            ('pairs', base, targets), ('original', old, targets),
            ('controls', base, {'safe', 'safe-reserve', 'stored', 'stored-reserve', 'deflate'}),
            ('repeat', base, {'stored', 'stored-reserve'})]:
        groups = read(root / (name + '.jsonl'), [reference, trial], cases, 9 if name == 'repeat' else 5)
        require(groups.keys() == expected, name)
        for case, rows in groups.items():
            if case in targets:
                require(all(r['released'] == 2158592 and r['verified'] == 512 for r in rows), case)
            results[name + '/' + case] = compare(rows)
            if name == 'pairs':
                stats = results[name + '/' + case]
                require(stats['wins'] >= 4 and stats['reduction'] >= 5, (case, 'timing gate'))
    builds, *probes = load('boundaries')
    require(builds['builds'] == [base, trial] and len(probes) == 8, 'allocation checks')
    for case, label, pairs in [('deflate', 'deflate', 3), ('small-files', 'target', 1)]:
        subset = [r for r in probes if r['case'] == case]
        require([(r['pair'], r['build']) for r in subset] ==
                [(p, i) for p in range(pairs) for i in ([1, 0] if p % 2 else [0, 1])], case)
        for row in subset:
            names, sizes = zip(*row['samples'])
            require(list(names) == ['StageSynced', 'BeforeTruncate'] * cases[label]['files']
                    and row['peak'] == max(sizes) and row['archive'] == cases[label]['archive'],
                    (case, 'allocation'))
    header, *growth = load('growth')
    require(header['builds'] == [base, trial] and
            [(r['pair'], r['build']) for r in growth] ==
            [(p, i) for p in range(5) for i in ([1, 0] if p % 2 else [0, 1])], 'growth runs')
    require(all(r['archive'] == cases['target']['archive'] and r['verified'] == 512 and
                r['payload'] == 2097152 and r['growth'][0][0] == 1 and r['peak'] > 0
                for r in growth), 'pre-cut observations')
    print(json.dumps(results, indent=2))


if __name__ == '__main__':
    main(Path(sys.argv[1]))
