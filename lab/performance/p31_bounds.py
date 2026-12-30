"""Check the controlled NTFS runs against their timing fixtures, without local logs."""
from collections import Counter, defaultdict
import json
import sys

from p31_audit import OUT, write_csv
from p31_capacity import CASES, CLUSTER, RESERVE
from p31_compare import HASHES, MODES, ROOT, require


def audit(paths):
    meta = json.loads((OUT / 'fixtures.json').read_text(encoding='utf8'))['fixtures']
    ranges, data = {}, []
    for path in paths:
        lines = iter(map(json.loads, path.read_text(encoding='utf8').splitlines()))
        head = next(lines)
        require(head['hashes'] == HASHES and head['reserve'] == RESERVE, head)
        pending = defaultdict(list)
        for r in lines:
            if 'source' in r:
                case = r['case']
                for field in ('expected', 'source'):
                    require(r[field] == meta[case][field], (case, field))
                continue
            label = (r['case'], r['mode'], r['build'])
            require(case == label[0], label)
            group = pending[label]
            if 'low' not in r:
                r.pop('log')
                require(r['start'] >= RESERVE and r['start'] % CLUSTER == 0, r)
                if not r['exit']:
                    require(r['verified'] == len(meta[case]['expected']) and
                            (r['status'] == 'ok') == (r['after'] >= RESERVE), r)
                else:
                    require(r['exit'] == 3 and r['status'] in ('stopped', 'refused'), r)
                if r['mode'] == 'safe' or r['status'] == 'refused':
                    require(r['unchanged'], r)
                group.append(r)
                data.append(r)
                continue
            require(label not in ranges and group and group[0]['start'] == RESERVE, label)
            low, high = r['low'], r['high']
            require(0 < high-low <= (16 if label[-1] == 'hatchzip' else 1)*CLUSTER, label)
            require([v['start'] for v in group[-2:]] == [low, high], label)
            for edge in (low, high):
                require(sum(v['start'] == edge for v in group) >= 2, label)
            bad = max(v['start'] for v in group if v['status'] != 'ok')
            good = min(v['start'] for v in group if v['status'] == 'ok')
            stable = bad == low and good == high and r['repeated']
            ranges[label] = dict(**r, stable=stable, trials=len(group),
                                 minimumSuccess=good, maximumFailure=bad,
                                 lowStatus=group[-2]['status'], highStatus=group[-1]['status'])
            del pending[label]
        require(not pending, 'Unfinished capacity group')
    require(set(ranges) == {(case, mode, key) for case in CASES for mode in MODES
                            for key in HASHES}, 'Incomplete coverage')
    write_csv(OUT / 'bounds.csv', list(ranges.values()))
    write_csv(OUT / 'capacity.csv', data)
    print(len(data), Counter(r['status'] for r in data))
    for case in CASES:
        for mode in MODES:
            print(case, mode, [(ranges[case, mode, b]['low']-RESERVE,
                                ranges[case, mode, b]['high']-RESERVE,
                                ranges[case, mode, b]['stable']) for b in HASHES])


if __name__ == '__main__':
    audit([ROOT / f'capacity{x}.jsonl' for x in sys.argv[1:]])
