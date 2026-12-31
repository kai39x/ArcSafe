"""Recheck only the published P31 data. No drive setup or executable runs."""
from collections import Counter, defaultdict
import csv
import json
from statistics import median

from p31_audit import OUT, summarize
from p31_compare import GROUPS, HASHES, MODES, POLICIES, order, p, require


def rows(name):
    with (OUT / name).open(encoding='utf8') as stream:
        return list(csv.DictReader(stream))


def main():
    manifest = json.loads((OUT / 'fixtures.json').read_text(encoding='utf8'))
    fixtures = manifest['fixtures']
    raw = rows('runs.csv')
    it = iter(raw)
    for group, cases in GROUPS.items():
        require(manifest['runs'][group]['hashes'] == HASHES, group)
        for case in cases:
            for mode in MODES:
                for reserve in POLICIES:
                    for i in range(2 if group == 'large' else 10):
                        for key in order(i):
                            r = next(it)
                            require((r['case'], r['mode'], r['reserve'], r['pair'], r['build']) ==
                                    (case, mode, str(reserve or ''), str(i+1), key), r)
                            require(r['extractExit'] == r['preflightExit'] == '0' and
                                    int(r['verifiedFiles']) == len(fixtures[case]['expected']), r)
                            if mode == 'safe':
                                require(r['sourcePreserved'] == 'True', r)
                            else:
                                require(int(r['sourceAllocatedBytesBefore']) >
                                        int(r['sourceAllocatedBytesAfter']), r)
                            for metric in p.METRICS:
                                r[metric] = float(r[metric]) if metric.endswith('Seconds') else int(r[metric])
    require(next(it, None) is None and len(raw) == 864, 'Timing count')
    summary = summarize(raw)
    for r, expected in zip(rows('summary.csv'), summary, strict=True):
        require(r == {k: '' if v is None else str(v) for k, v in expected.items()}, expected)
    wins = Counter()
    groups = defaultdict(lambda: defaultdict(list))
    for r in raw:
        if r['case'] != p.LARGE_CASE:
            groups[r['case'], r['mode'], r['reserve']][r['build']].append(r['extractSeconds'])
    for entries in groups.values():
        a, b = entries['p30'], entries['hatchzip']
        verdict = 'open'
        for label, x, y in [('p30', a, b), ('hatchzip', b, a)]:
            if median(x) <= .95*median(y) and sum(i < j for i, j in zip(x, y, strict=True)) >= 8:
                verdict = label
        wins[verdict] += 1
    print('Time only', wins, 'vs pre20',
          sum(bool(r['p30TimeGate']) for r in summary if r['build'] == 'pre20'))
    trials = defaultdict(list)
    for r in rows('capacity.csv'):
        trials[r['case'], r['mode'], r['build']].append(r)
        require(r['status'] in ('ok', 'refused', 'stopped'), r)
        if r['status'] == 'ok':
            require(r['exit'] == '0' and int(r['verified']) == len(fixtures[r['case']]['expected'])
                    and int(r['after']) >= p.KEEP_FREE, r)
        else:
            require(r['exit'] == '3' and r['verified'] == '0', r)
        if r['status'] == 'refused' or r['mode'] == 'safe':
            require(r['unchanged'] == 'True', r)
    bounds = rows('bounds.csv')
    require(len(bounds) == len(trials) == 42, 'Scope')
    for r in bounds:
        group = trials.pop((r['case'], r['mode'], r['build']))
        bad = max(int(v['start']) for v in group if v['status'] != 'ok')
        good = min(int(v['start']) for v in group if v['status'] == 'ok')
        require((bad, good, len(group)) == tuple(int(r[k]) for k in
                ('maximumFailure', 'minimumSuccess', 'trials')), r)
        require([v['start'] for v in group[-2:]] == [r['low'], r['high']], r)
        require((r['stable'] == 'True') == (bad < good), r)
    counts = Counter()
    # The separately generated RAR recovery set has its own container identity.
    rar_source = json.loads((OUT / 'recovery-rar.json').read_text(encoding='utf8'))
    with (OUT / 'recovery.jsonl').open(encoding='utf8') as stream:
        for r in map(json.loads, stream):
            f = fixtures[r['case']]
            source = rar_source if r['case'] == 'split-rar' else f['source']
            require(r['done'] and r['original'] == source and r['verified'] == f['expected']
                    and r['exit'] == (3 if r['resumed'] else 0) and r['changed'], r)
            counts[r['case'], r['build'], r['start']] += 1
    require(len(counts) == 8 and set(counts.values()) == {4}, counts)
    require((OUT / 'detached.txt').read_text().strip() == 'Detached', 'No detach marker')
    print('Verified', len(raw), 'timings,', len(bounds), 'bounds,', sum(counts.values()), 'rechecks')


if __name__ == '__main__':
    main()
