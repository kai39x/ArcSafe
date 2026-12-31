"""Validate paired P31 observations, then export path-free data and statistics."""
from collections import defaultdict
import csv
import json
from pathlib import Path
import statistics as stats
import sys

from p31_compare import GROUPS, HASHES, MODES, POLICIES, ROOT, engine, order, p, require

OUT = Path('docs/arcsafe-progress/evidence/P31')
FIELDS = ('case', 'mode', 'reserve', 'pair', 'build', 'preflightExit', 'extractExit',
          'verifiedFiles', 'sourcePreserved', 'sourceAllocatedBytesBefore',
          'sourceAllocatedBytesAfter', 'sampleCount', 'missed', *p.METRICS)


def dump(path, data):
    path.write_text(json.dumps(data, ensure_ascii=False, indent=2) + '\n', encoding='utf8')


def write_csv(path, rows):
    with path.open('w', newline='', encoding='utf8') as stream:
        writer = csv.DictWriter(stream, fieldnames=rows[0].keys(), lineterminator='\n')
        writer.writeheader()
        writer.writerows(rows)


def audit(group):
    lines = (ROOT / f'{group}.jsonl').read_text(encoding='utf8').splitlines()
    it = iter(map(json.loads, lines))
    head = next(it)
    rounds = 2 if group == 'large' else 10
    require(head['rounds'] == rounds and head['hashes'] == HASHES and
            set(head['negative']) == {'missing', 'wrongSize', 'wrongHashSameSize'}, head)
    data, metadata = [], {}
    for case in GROUPS[group]:
        master = next(it)
        require(master['case'] == case, case)
        metadata[case] = master
        master['commands'] = {}
        for mode in MODES:
            for reserve in POLICIES:
                before = set()
                for i in range(rounds):
                    for key in order(i):
                        r = next(it)
                        label = case, mode, reserve, i+1, key
                        require(tuple(r[k] for k in FIELDS[:5]) == label, label)
                        require(r['engine'] == engine(key) and r['status'] == 'ok'
                                and not r['preflightExit'] and not r['extractExit']
                                and r['verifiedFiles'] == len(master['expected']), label)
                        args = p.commands(engine(key), mode, case, next(iter(master['source'])), reserve)
                        require(args == (r['preflightArgs'], r['extractArgs']), label)
                        master['commands'][f'{engine(key)}/{mode}/{reserve or "default"}'] = args
                        require(all(r[k] >= 0 for k in p.METRICS) and r['peakWorkingSetBytes'] > 0
                                and r['sampleCount'] >= 2 and 0 <= r['missed'] <= r['sampleCount']-2,
                                label)
                        before.add(r['sourceAllocatedBytesBefore'])
                        if mode == 'safe':
                            require(r['sourcePreserved'] and r['sourceAllocatedBytesBefore']
                                    == r['sourceAllocatedBytesAfter'], label)
                        else:
                            require(r['sourceAllocatedBytesAfter'] < r['sourceAllocatedBytesBefore'], label)
                        data.append({k: r.get(k) for k in FIELDS})
                require(len(before) == 1, before)
    require(next(it, None) is None, 'Unexpected trial')
    return data, metadata, head


def summarize(data):
    groups = defaultdict(lambda: defaultdict(list))
    for row in data:
        groups[row['case'], row['mode'], row['reserve']][row['build']].append(row)
    output = []
    for (case, mode, reserve), entries in groups.items():
        current = [r['extractSeconds'] for r in entries['p30']]
        for key, rows in entries.items():
            record = dict(case=case, mode=mode, reserve=reserve, build=key, n=len(rows))
            for metric in p.METRICS:
                values = [r[metric] for r in rows]
                record.update({metric + '_' + agg: f(values) for agg, f in
                               [('min', min), ('median', stats.median), ('max', max)]})
            if key != 'p30':
                baseline = [r['extractSeconds'] for r in rows]
                record['p30Faster'] = sum(a < b for a, b in zip(current, baseline, strict=True))
                record['p30SavingsPct'] = 100 * (1 - stats.median(current)/stats.median(baseline))
                record['p30TimeGate'] = (record['p30Faster'] >= 8 and record['p30SavingsPct'] >= 5
                                         if len(rows) == 10 else None)
            else:
                record.update(p30Faster=None, p30SavingsPct=None, p30TimeGate=None)
            output.append(record)
    return output


def main(groups):
    data, fixtures, heads = [], {}, {}
    for group in groups:
        rows, meta, head = audit(group)
        print(group, len(rows), 'verified', sum(row['verifiedFiles'] for row in rows))
        data.extend(rows)
        fixtures.update(meta)
        heads[group] = head
    summary = summarize(data)
    for r in summary:
        if r['build'] == 'hatchzip':
            print(r['case'], r['mode'], r['reserve'], r['p30Faster'],
                  round(r['p30SavingsPct'], 1), r['p30TimeGate'])
    if list(groups) == list(GROUPS):
        OUT.mkdir(exist_ok=True)
        write_csv(OUT / 'runs.csv', data)
        write_csv(OUT / 'summary.csv', summary)
        dump(OUT / 'fixtures.json', dict(runs=heads, fixtures=fixtures))


if __name__ == '__main__':
    main(sys.argv[1:] or GROUPS)
